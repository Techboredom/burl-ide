import type { Job, JobEvent, ProjectTaskPriority } from "../types";

export interface SuggestedAction {
  id: string;
  title: string;
  description: string;
  prompt: string;
  sourceSeq: number;
  sectionTitle: string;
  priority: ProjectTaskPriority;
}

const ACTION_HEADING_PATTERNS: RegExp[] = [
  /\bsuggested\s+(?:actions?|next\s+steps?|improvements?|follow[- ]?ups?|tasks?|changes?)\b/i,
  /\bnext\s+steps?\b/i,
  /\brecommended\s+(?:actions?|next\s+steps?|improvements?|changes?|fixes?)\b/i,
  /\brecommendations?\b/i,
  /\bfollow[- ]?ups?(?:\s+(?:actions?|tasks?|items?|work|steps?))?\b/i,
  /\baction\s+items?\b/i,
  /\b(?:to[- ]?do|remaining\s+work|future\s+work|quick\s+wins?|proposed\s+changes?|potential\s+improvements?)\b/i,
];

function isActionHeading(text: string): boolean {
  const clean = stripInlineMarkdown(text).replace(/:+\s*$/, "").trim();
  if (!clean || clean.length > 90) return false;
  return ACTION_HEADING_PATTERNS.some((re) => re.test(clean));
}

function stripInlineMarkdown(text: string): string {
  return text
    .replace(/\[([^\]]+)\]\([^)]+\)/g, "$1")
    .replace(/`([^`]+)`/g, "$1")
    .replace(/\*\*([^*]+)\*\*/g, "$1")
    .replace(/__([^_]+)__/g, "$1")
    .replace(/\*([^*]+)\*/g, "$1")
    .replace(/_([^_]+)_/g, "$1")
    .replace(/\s+/g, " ")
    .trim();
}

function detectPriority(raw: string): ProjectTaskPriority {
  if (/\[(?:p0|urgent|critical)\]|(?:\b(?:p0|urgent|critical)\s*[:\]-])/i.test(raw)) {
    return "urgent";
  }
  if (/\[(?:p1|high)\]|(?:\b(?:p1|high\s+priority)\s*[:\]-])/i.test(raw)) {
    return "high";
  }
  if (/\[(?:p3|low)\]|(?:\b(?:p3|low\s+priority)\s*[:\]-])/i.test(raw)) {
    return "low";
  }
  return "medium";
}

function stripPriorityPrefix(text: string): string {
  return text
    .replace(/^\s*\[(?:p[0-3]|urgent|critical|high|medium|low)\]\s*[-:–—]?\s*/i, "")
    .trim();
}

function deriveTitleAndDescription(rawItem: string): { title: string; description: string } {
  const lines = rawItem
    .split("\n")
    .map((l) => l.trimEnd())
    .filter((l, idx) => idx === 0 || l.trim().length > 0);
  const firstLine = stripPriorityPrefix(lines[0]?.trim() ?? "");
  const restLines = lines.slice(1).join("\n").trim();

  // Pattern 1: Leading bold phrase like `**Add unit tests**: cover edge cases...` or `**Add unit tests** — ...`
  const boldLead = firstLine.match(/^\*\*([^*]{3,110})\*\*\s*(?:[:—–-]\s*(.*))?$/);
  if (boldLead) {
    const title = truncateClean(stripInlineMarkdown(boldLead[1]), 90);
    const tail = boldLead[2]?.trim() ?? "";
    const description = [tail, restLines].filter(Boolean).join("\n").trim() || title;
    return { title, description };
  }

  // Pattern 2: Plain `Short label: longer explanation`
  const colonSplit = firstLine.match(/^([^:]{4,80}):\s+(.+)$/);
  if (colonSplit && !/^https?$/i.test(colonSplit[1].trim())) {
    const title = truncateClean(stripInlineMarkdown(colonSplit[1]), 90);
    const description = [colonSplit[2].trim(), restLines].filter(Boolean).join("\n").trim();
    return { title, description };
  }

  // Pattern 3: Em/en dash separator `Short label — explanation`
  const dashSplit = firstLine.match(/^(.{4,80})\s+[—–]\s+(.+)$/);
  if (dashSplit) {
    const title = truncateClean(stripInlineMarkdown(dashSplit[1]), 90);
    const description = [dashSplit[2].trim(), restLines].filter(Boolean).join("\n").trim();
    return { title, description };
  }

  const plainFirst = stripInlineMarkdown(firstLine);
  const sentenceMatch = plainFirst.match(/^(.{12,88}?[.!?])(?:\s+|$)/);
  const title = truncateClean(sentenceMatch ? sentenceMatch[1].replace(/[.!?]+$/, "") : plainFirst, 88);
  const fullDesc = [firstLine, restLines].filter(Boolean).join("\n").trim();
  return { title, description: fullDesc };
}

function truncateClean(text: string, maxLen: number): string {
  const trimmed = text.trim();
  if (trimmed.length <= maxLen) return trimmed;
  const sliced = trimmed.slice(0, maxLen - 1);
  const lastSpace = sliced.lastIndexOf(" ");
  return `${(lastSpace > maxLen * 0.55 ? sliced.slice(0, lastSpace) : sliced).trim()}…`;
}

function buildActionPrompt(title: string, description: string, job?: Job): string {
  const body =
    description && description.trim() !== title.trim()
      ? `${title}\n\n${description.trim()}`
      : title;
  if (job?.title) {
    return `${body}\n\nContext: Follow-up suggested action from job "${job.title}".`;
  }
  return body;
}

function slugKey(title: string, description: string): string {
  return stripInlineMarkdown(`${title} ${description}`)
    .toLowerCase()
    .replace(/[^a-z0-9]+/g, " ")
    .trim()
    .slice(0, 120);
}

interface RawExtractedItem {
  raw: string;
  sectionTitle: string;
}

function parseMarkdownForActions(markdown: string, includeUncheckedTasks: boolean): RawExtractedItem[] {
  const results: RawExtractedItem[] = [];
  const lines = markdown.replace(/\r\n/g, "\n").split("\n");

  let inFence = false;
  let fenceChar = "";
  let inActionSection = false;
  let actionHeadingLevel = 0;
  let currentSectionTitle = "Suggested Actions";

  let activeItemLines: string[] | null = null;
  let activeItemIndent = 0;

  const flushActive = () => {
    if (activeItemLines && activeItemLines.length > 0) {
      const joined = activeItemLines.join("\n").trim();
      if (joined.length >= 6) {
        results.push({ raw: joined, sectionTitle: currentSectionTitle });
      }
    }
    activeItemLines = null;
  };

  for (let i = 0; i < lines.length; i++) {
    const line = lines[i];
    const trimmed = line.trim();

    // Track fenced code blocks so code snippets aren't treated as headings/bullets.
    const fenceMatch = trimmed.match(/^(`{3,}|~{3,})/);
    if (fenceMatch) {
      const ch = fenceMatch[1][0];
      if (!inFence) {
        inFence = true;
        fenceChar = ch;
      } else if (ch === fenceChar) {
        inFence = false;
        fenceChar = "";
      }
      continue;
    }
    if (inFence) continue;

    // Horizontal rule ends an active action section
    if (/^(?:---+|\*\*\*+|___+)\s*$/.test(trimmed)) {
      flushActive();
      inActionSection = false;
      continue;
    }

    // ATX Markdown heading (# ... #### ...)
    const headingMatch = trimmed.match(/^(#{1,4})\s+(.+?)\s*#*$/);
    if (headingMatch) {
      flushActive();
      const level = headingMatch[1].length;
      const headingText = headingMatch[2].trim();
      if (isActionHeading(headingText)) {
        inActionSection = true;
        actionHeadingLevel = level;
        currentSectionTitle = stripInlineMarkdown(headingText).replace(/:+\s*$/, "");
      } else if (inActionSection && level <= actionHeadingLevel) {
        inActionSection = false;
      } else if (inActionSection && level > actionHeadingLevel) {
        // Subheading inside an action section (e.g. `### High Priority`) stays in section
        currentSectionTitle = stripInlineMarkdown(headingText).replace(/:+\s*$/, "");
      }
      continue;
    }

    // Bold standalone lead-in line like `**Suggested Actions:**` or `**Next Steps**`
    const boldHeadingMatch = trimmed.match(/^\*\*([^*]{3,80})\*\*:?\s*$/);
    if (boldHeadingMatch && isActionHeading(boldHeadingMatch[1])) {
      flushActive();
      inActionSection = true;
      actionHeadingLevel = 4;
      currentSectionTitle = stripInlineMarkdown(boldHeadingMatch[1]).replace(/:+\s*$/, "");
      continue;
    }

    // Plain label ending in colon like `Next steps:`
    if (
      !trimmed.startsWith("-") &&
      !trimmed.startsWith("*") &&
      !trimmed.startsWith("+") &&
      /^[A-Za-z][^:]{2,60}:\s*$/.test(trimmed) &&
      isActionHeading(trimmed)
    ) {
      flushActive();
      inActionSection = true;
      actionHeadingLevel = 4;
      currentSectionTitle = stripInlineMarkdown(trimmed).replace(/:+\s*$/, "");
      continue;
    }

    const indent = line.length - line.trimStart().length;

    if (inActionSection) {
      // Check for a bullet or numbered item
      const bulletMatch = line.match(/^(\s*)(?:[-*+]\s+(?:\[\s\]\s+)?|\d+[.)]\s+)(.+)$/);
      // Skip already-checked `[x]` items
      const checkedMatch = line.match(/^(\s*)[-*+]\s+\[[xX]\]\s+/);
      if (checkedMatch) {
        if (activeItemLines && indent <= activeItemIndent) {
          flushActive();
        }
        continue;
      }

      if (bulletMatch) {
        const itemIndent = bulletMatch[1].length;
        const itemText = bulletMatch[2].trim();
        if (activeItemLines && itemIndent > activeItemIndent) {
          // Sub-bullet belonging to current action item
          activeItemLines.push(`  - ${itemText}`);
        } else {
          flushActive();
          activeItemIndent = itemIndent;
          activeItemLines = [itemText];
        }
        continue;
      }

      if (trimmed === "") {
        // Blank line might separate items or end the section; keep active item closed
        flushActive();
        continue;
      }

      if (activeItemLines && indent > activeItemIndent) {
        // Indented continuation paragraph for the current bullet
        activeItemLines.push(`  ${trimmed}`);
        continue;
      }

      // Non-indented prose after items ends the action list section
      if (results.length > 0 && !activeItemLines) {
        inActionSection = false;
      }
    } else if (includeUncheckedTasks) {
      // Outside explicit action headings, still capture unchecked task checkboxes `- [ ] ...`
      const taskMatch = line.match(/^(\s*)[-*+]\s+\[\s\]\s+(.+)$/);
      if (taskMatch) {
        flushActive();
        activeItemIndent = taskMatch[1].length;
        currentSectionTitle = "Checklist Items";
        activeItemLines = [taskMatch[2].trim()];
        continue;
      }
      if (activeItemLines) {
        if (trimmed === "") {
          flushActive();
        } else if (indent > activeItemIndent) {
          activeItemLines.push(`  ${trimmed}`);
        } else {
          flushActive();
        }
      }
    }
  }

  flushActive();
  return results;
}

interface AssistantMessageEntry {
  seq: number;
  text: string;
}

function collectAssistantMessages(events: JobEvent[]): AssistantMessageEntry[] {
  const messages: AssistantMessageEntry[] = [];
  let streamSeq = 0;
  let streamRole = "";
  let streamMsgId: string | null = null;
  let streamText = "";

  const flushStream = () => {
    if (streamText.trim()) {
      messages.push({ seq: streamSeq, text: streamText });
    }
    streamSeq = 0;
    streamRole = "";
    streamMsgId = null;
    streamText = "";
  };

  for (const ev of events) {
    const p = ev.payload;
    if (p.kind === "agent_message_delta") {
      if (p.role === "user") continue;
      const msgId = p.message_id ?? null;
      if (streamText && streamRole === p.role && streamMsgId === msgId) {
        streamText += p.delta;
        streamSeq = ev.seq;
      } else {
        flushStream();
        streamSeq = ev.seq;
        streamRole = p.role;
        streamMsgId = msgId;
        streamText = p.delta;
      }
    } else if (p.kind === "agent_message") {
      if (p.role === "user") {
        flushStream();
        continue;
      }
      const normFinal = p.text.trim();
      const normStream = streamText.trim();
      if (
        normStream &&
        (normFinal === normStream ||
          normFinal.startsWith(normStream) ||
          normStream.startsWith(normFinal))
      ) {
        streamText = "";
        streamSeq = 0;
      } else {
        flushStream();
      }
      if (normFinal) {
        messages.push({ seq: ev.seq, text: p.text });
      }
    } else if (p.kind !== "usage_updated" && p.kind !== "thinking") {
      flushStream();
    }
  }
  flushStream();
  return messages;
}

/**
 * Extracts actionable follow-up suggestions from a job's assistant messages
 * (e.g. `## Suggested Actions`, `## Next Steps`, `## Recommendations`, or `- [ ]` checklists).
 */
export function extractSuggestedActions(events: JobEvent[], job?: Job): SuggestedAction[] {
  const messages = collectAssistantMessages(events);
  if (messages.length === 0) return [];

  const seen = new Set<string>();
  const actions: SuggestedAction[] = [];
  const lastIndex = messages.length - 1;

  // Walk newest messages first so final summary recommendations come first.
  for (let idx = lastIndex; idx >= 0; idx--) {
    const msg = messages[idx];
    const parsed = parseMarkdownForActions(msg.text, idx === lastIndex);
    for (let itemIdx = 0; itemIdx < parsed.length; itemIdx++) {
      const item = parsed[itemIdx];
      const priority = detectPriority(item.raw);
      const { title, description } = deriveTitleAndDescription(item.raw);
      if (!title || title.length < 4) continue;
      const key = slugKey(title, description);
      if (!key || seen.has(key)) continue;
      seen.add(key);

      actions.push({
        id: `sa-${msg.seq}-${itemIdx}`,
        title,
        description,
        prompt: buildActionPrompt(title, description, job),
        sourceSeq: msg.seq,
        sectionTitle: item.sectionTitle,
        priority,
      });

      if (actions.length >= 25) {
        return actions;
      }
    }
  }

  return actions;
}
