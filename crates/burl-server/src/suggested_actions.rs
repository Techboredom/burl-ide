//! Server-side extraction of actionable follow-up items from completed job output.
//!
//! Mirrors the core heading/list heuristics used by the Web UI (`web/src/utils/suggestedActions.ts`)
//! so that jobs with `auto_spawn_jobs` enabled can automatically spawn follow-up jobs on completion.

use burl_core::{EventPayload, JobEvent, ProjectTaskPriority};
use regex::Regex;
use std::collections::HashSet;
use std::sync::OnceLock;

/// A structured follow-up action extracted from a completed job's assistant output.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExtractedSuggestedAction {
    pub title: String,
    pub prompt: String,
    pub priority: ProjectTaskPriority,
}

fn section_heading_regex() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(
            r"(?i)^(?:#{1,4}\s*|\*{2})?\s*(?:next\s+steps?|suggested\s+(?:actions?|next\s+steps?|follow[\s-]?ups?|tasks?|improvements?)|recommended\s+(?:actions?|next\s+steps?|follow[\s-]?ups?|tasks?|changes?)|recommendations?|follow[\s-]?ups?(?:\s+(?:actions?|tasks?|work|items?))?|action\s+items?|remaining\s+(?:work|tasks?|items?)|todo(?:s|\s+items?)?|proposed\s+(?:changes?|tasks?|next\s+steps?))\s*(?:\*{2})?:?\s*$",
        )
        .expect("valid section heading regex")
    })
}

fn markdown_heading_regex() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r"^\s*#{1,4}\s+\S").expect("valid markdown heading regex")
    })
}

fn list_item_regex() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r"^\s*(?:[-*+]\s+(?:\[\s*\]\s+)?|\d+[.)]\s+)(.+)$")
            .expect("valid list item regex")
    })
}

fn completed_checkbox_regex() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r"^\s*[-*+]\s+\[[xX]\]").expect("valid completed checkbox regex")
    })
}

fn bold_prefix_regex() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r"^\*\*([^*]{3,120})\*\*\s*(?:[:—–-]\s*(.*))?$")
            .expect("valid bold prefix regex")
    })
}

fn priority_tag_regex() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r"(?i)(?:^|[\s\[(])(p0|p1|p2|p3|urgent|critical|high|medium|low)(?:[\s\])\-:]|$)")
            .expect("valid priority tag regex")
    })
}

fn strip_markdown_inline(s: &str) -> String {
    s.replace("**", "")
        .replace("__", "")
        .replace('`', "")
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

fn infer_priority(text: &str) -> ProjectTaskPriority {
    if let Some(caps) = priority_tag_regex().captures(text) {
        if let Some(m) = caps.get(1) {
            return match m.as_str().to_ascii_lowercase().as_str() {
                "p0" | "urgent" | "critical" => ProjectTaskPriority::Urgent,
                "p1" | "high" => ProjectTaskPriority::High,
                "p3" | "low" => ProjectTaskPriority::Low,
                _ => ProjectTaskPriority::Medium,
            };
        }
    }
    ProjectTaskPriority::Medium
}

fn truncate_title(s: &str, max_chars: usize) -> String {
    let clean = strip_markdown_inline(s);
    let count = clean.chars().count();
    if count <= max_chars {
        return clean;
    }
    let truncated: String = clean.chars().take(max_chars.saturating_sub(1)).collect();
    format!("{}…", truncated.trim_end())
}

/// Extracts actionable follow-up suggestions from the final assistant messages of a job.
pub fn extract_suggested_actions(
    events: &[JobEvent],
    max_items: usize,
) -> Vec<ExtractedSuggestedAction> {
    if max_items == 0 {
        return Vec::new();
    }

    // Collect the last few non-empty assistant messages (most recent first, up to 3).
    let mut messages: Vec<&str> = Vec::new();
    for ev in events.iter().rev() {
        if let EventPayload::AgentMessage { text, .. } = &ev.payload {
            let trimmed = text.trim();
            if !trimmed.is_empty() {
                messages.push(trimmed);
                if messages.len() >= 3 {
                    break;
                }
            }
        }
    }
    messages.reverse();

    let mut out = Vec::new();
    let mut seen_keys: HashSet<String> = HashSet::new();

    for msg in messages {
        let mut in_section = false;
        let mut in_code_fence = false;

        for raw_line in msg.lines() {
            let trimmed = raw_line.trim();
            if trimmed.starts_with("```") {
                in_code_fence = !in_code_fence;
                continue;
            }
            if in_code_fence {
                continue;
            }

            if section_heading_regex().is_match(trimmed) {
                in_section = true;
                continue;
            }

            if in_section && markdown_heading_regex().is_match(trimmed) {
                // Reached a new unrelated heading.
                in_section = false;
                continue;
            }

            if !in_section {
                continue;
            }

            if trimmed.is_empty() || completed_checkbox_regex().is_match(trimmed) {
                continue;
            }

            let Some(caps) = list_item_regex().captures(raw_line) else {
                continue;
            };
            let item_raw = caps.get(1).map(|m| m.as_str().trim()).unwrap_or("");
            if item_raw.len() < 12 {
                continue;
            }

            let priority = infer_priority(item_raw);
            let (title, prompt) = if let Some(bcaps) = bold_prefix_regex().captures(item_raw) {
                let heading = bcaps.get(1).map(|m| m.as_str().trim()).unwrap_or("");
                let rest = bcaps.get(2).map(|m| m.as_str().trim()).unwrap_or("");
                let clean_title = truncate_title(heading, 96);
                let full_prompt = if rest.is_empty() {
                    strip_markdown_inline(heading)
                } else {
                    format!("{}: {}", strip_markdown_inline(heading), rest)
                };
                (clean_title, full_prompt)
            } else {
                let clean_title = truncate_title(item_raw, 96);
                (clean_title, item_raw.to_string())
            };

            let dedup_key = title.to_ascii_lowercase();
            if dedup_key.len() < 6 || !seen_keys.insert(dedup_key) {
                continue;
            }

            out.push(ExtractedSuggestedAction {
                title,
                prompt,
                priority,
            });
            if out.len() >= max_items {
                return out;
            }
        }
    }

    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::Utc;
    use uuid::Uuid;

    fn msg_event(seq: u64, text: &str) -> JobEvent {
        JobEvent {
            job_id: Uuid::new_v4(),
            seq,
            ts: Utc::now(),
            payload: EventPayload::AgentMessage {
                role: "assistant".into(),
                text: text.into(),
            },
        }
    }

    #[test]
    fn extracts_actionable_items_from_next_steps_and_respects_completed_boxes() {
        let events = vec![msg_event(
            1,
            r#"
## Summary
Implemented the parser changes and verified tests pass.

## Next Steps
- [x] Already finished item that should be skipped
- [ ] **Add benchmark suite** — Add criterion benchmarks for the new tokenizer.
- [P1] **Harden error handling**: Return structured errors on truncated UTF-8 streams.
- **Update API docs**: Document the new query parameter in README.md.

## Notes
- Not an action item because it is under Notes.
"#,
        )];

        let actions = extract_suggested_actions(&events, 5);
        assert_eq!(actions.len(), 3);
        assert_eq!(actions[0].title, "Add benchmark suite");
        assert_eq!(actions[0].priority, ProjectTaskPriority::Medium);
        assert!(actions[0].prompt.contains("criterion benchmarks"));

        assert_eq!(actions[1].priority, ProjectTaskPriority::High);
        assert!(actions[1].prompt.contains("truncated UTF-8"));

        assert_eq!(actions[2].title, "Update API docs");
    }

    #[test]
    fn respects_max_items_and_ignores_code_fences() {
        let events = vec![msg_event(
            1,
            r#"
### Suggested Actions
```markdown
- Fake item inside code fence should be ignored completely
```
1. Add integration tests for the rate limiter middleware
2. Refactor the retry loop into a shared helper module
3. Wire Prometheus metrics for dropped connections
"#,
        )];

        let actions = extract_suggested_actions(&events, 2);
        assert_eq!(actions.len(), 2);
        assert!(actions[0].title.contains("Add integration tests"));
        assert!(actions[1].title.contains("Refactor the retry loop"));
    }
}
