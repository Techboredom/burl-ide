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

const NON_ACTION_HEADING_PATTERNS: RegExp[] = [
  /\bwhat\s+(?:i'?d|to)\s+leave\s+alone\b/i,
  /\bwhat\s+works?\s+well\b/i,
  /\bwhat'?s\s+(?:working|already\s+strong|going\s+well|done\s+well)\b/i,
  /\balready\s+(?:strong|solid|good|working)\b/i,
  /^(?:strengths?|pros|positives?|good\s+parts?|summary|overview|tl;?dr|context|background|conclusion|methodology|scope|files?\s+(?:changed|modified|reviewed)|tests?\s+(?:run|results?)|verification)$/i,
];

const ACTION_HEADING_PATTERNS: RegExp[] = [
  /\bsuggested\b/i,
  /\bsuggestions?\b/i,
  /\bnext\s+steps?\b/i,
  /\brecommend(?:ed|ations?)\b/i,
  /\bfollow[- ]?ups?\b/i,
  /\baction\s+items?\b/i,
  /\b(?:bugs?|issues?|defects?|vulnerabilities|findings?|security|hardening|fix\s+first)\b/i,
  /\b(?:duplicated|duplicate|overly\s+complicated|unneeded|unused|dead|redundant)\s+code\b/i,
  /\b(?:fixes?|remediation|refactoring(?:\s+opportunities)?|cleanup|tech(?:nical)?\s+debt|code\s+smells?|improvements?|optimizations?|priorities|to[- ]?do|remaining\s+work|future\s+work|quick\s+wins?|proposed\s+changes?|opportunities|hygiene)\b/i,
];

const RECOMMENDATION_INTRO_RE =
  /\b(?:recommendations?|suggested\s+(?:actions?|next\s+steps?|improvements?|changes?|fixes?)|action\s+items?|prioritized\s+(?:findings?|issues?|improvements?|fixes?|list))\b/i;

const ACTIONABLE_TABLE_HEADER_RE =
  /\b(?:suggestion|recommendation|fix|action|remediation|change|refactor|improvement|proposed|solution|mitigation|next\s+step)\b/i;

const PRIORITY_TABLE_HEADER_RE = /\b(?:priority|severity|impact|urgency)\b/i;

function isNonActionHeading(text: string): boolean {
  const clean = stripInlineMarkdown(text).replace(/:+\s*$/, "").trim();
  if (!clean) return false;
  return NON_ACTION_HEADING_PATTERNS.some((re) => re.test(clean));
}

function isActionHeading(text: string): boolean {
  const clean = stripInlineMarkdown(text).replace(/:+\s*$/, "").trim();
  if (!clean || clean.length > 100) return false;
  if (isNonActionHeading(clean)) return false;
  return ACTION_HEADING_PATTERNS.some((re) => re.test(clean));
}

function stripInlineMarkdown(text: string): string {
  return text
    .replace(/[\u2018\u2019]/g, "'")
    .replace(/\[([^\]]+)\]\([^)]+\)/g, "$1")
    .replace(/`([^`]+)`/g, "$1")
    .replace(/\*\*([^*]+)\*\*/g, "$1")
    .replace(/(^|[\s(])__([^_\n]+)__(?=[\s).,!?:;]|$)/g, "$1$2")
    .replace(/\*([^*]+)\*/g, "$1")
    .replace(/(^|[\s(])_([^_\n]+)_(?=[\s).,!?:;]|$)/g, "$1$2")
    .replace(/\s+/g, " ")
    .trim();
}

function detectPriority(raw: string, sectionTitle = ""): ProjectTaskPriority {
  if (/\[(?:p0|urgent|critical)\]|(?:\b(?:p0|urgent|critical)\s*[:\]-])/i.test(raw)) {
    return "urgent";
  }
  if (/\[(?:p1|high)\]|(?:\b(?:p1|high\s+priority)\s*[:\]-])/i.test(raw)) {
    return "high";
  }
  if (/\[(?:p3|low)\]|(?:\b(?:p3|low\s+priority)\s*[:\]-])/i.test(raw)) {
    return "low";
  }
  if (/\b(?:p0|critical|urgent)\b/i.test(sectionTitle)) {
    return "urgent";
  }
  if (/\b(?:p1|high\s+priority|bugs?\s+to\s+fix|bugs?|security|vulnerabilities)\b/i.test(sectionTitle)) {
    return "high";
  }
  if (/\b(?:p3|low\s+priority|unneeded|unused|dead\s+code|cleanup|nice\s+to\s+have|future\s+work)\b/i.test(sectionTitle)) {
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
  priorityOverride?: ProjectTaskPriority;
}

function splitMarkdownTableRow(line: string): string[] | null {
  const trimmed = line.trim();
  if (!trimmed.includes("|")) return null;
  let inner = trimmed;
  if (inner.startsWith("|")) inner = inner.slice(1);
  if (inner.endsWith("|")) inner = inner.slice(0, -1);
  const cells = inner.split("|").map((c) => c.trim());
  return cells.length >= 2 ? cells : null;
}

function isMarkdownTableSeparator(line: string): boolean {
  const cells = splitMarkdownTableRow(line);
  if (!cells) return false;
  return cells.every((c) => /^:?-{2,}:?$/.test(c));
}

function parseTablePriority(cell: string): ProjectTaskPriority | undefined {
  const lower = stripInlineMarkdown(cell).toLowerCase();
  if (/\b(?:p0|critical|urgent)\b/.test(lower)) return "urgent";
  if (/\b(?:p1|high)\b/.test(lower)) return "high";
  if (/\b(?:p3|low|minor|nit)\b/.test(lower)) return "low";
  if (/\b(?:p2|medium|moderate)\b/.test(lower)) return "medium";
  return undefined;
}

function parseMarkdownForActions(markdown: string, includeUncheckedTasks: boolean): RawExtractedItem[] {
  const results: RawExtractedItem[] = [];
  const lines = markdown.replace(/\r\n/g, "\n").split("\n");

  let inFence = false;
  let fenceChar = "";
  let inActionSection = false;
  let sawRecommendationIntro = false;
  let actionHeadingLevel = 0;
  let sectionRootTitle = "Suggested Actions";
  let currentSectionTitle = "Suggested Actions";

  let activeItemLines: string[] | null = null;
  let activeItemIndent = 0;

  // Track subheadings (e.g. `### 1. Add rate limiting`) inside an action section:
  // if a subheading has prose paragraphs but no bullets/tables underneath, emit it as an item.
  let pendingSubheading: { title: string; parentSection: string; bodyLines: string[]; hadChildren: boolean } | null =
    null;

  const flushActive = () => {
    if (activeItemLines && activeItemLines.length > 0) {
      const joined = activeItemLines.join("\n").trim();
      if (joined.length >= 6) {
        results.push({ raw: joined, sectionTitle: currentSectionTitle });
        if (pendingSubheading) pendingSubheading.hadChildren = true;
      }
    }
    activeItemLines = null;
  };

  const flushPendingSubheading = () => {
    if (pendingSubheading && !pendingSubheading.hadChildren) {
      const cleanTitle = pendingSubheading.title.replace(/^\d+[.)]\s+/, "").trim();
      const body = pendingSubheading.bodyLines.join("\n").trim();
      if (cleanTitle.length >= 4 && body.length >= 10) {
        results.push({
          raw: `**${cleanTitle}**: ${body}`,
          sectionTitle: pendingSubheading.parentSection,
        });
      }
    }
    pendingSubheading = null;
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
      flushPendingSubheading();
      inActionSection = false;
      continue;
    }

    // ATX Markdown heading (# ... ##### ...)
    const headingMatch = trimmed.match(/^(#{1,5})\s+(.+?)\s*#*$/);
    if (headingMatch) {
      flushActive();
      flushPendingSubheading();
      const level = headingMatch[1].length;
      const headingText = headingMatch[2].trim();
      const isNumberedReviewHeading =
        sawRecommendationIntro && /^\d+[.)]\s+\S/.test(stripInlineMarkdown(headingText));
      if (isActionHeading(headingText) || (isNumberedReviewHeading && !isNonActionHeading(headingText))) {
        inActionSection = true;
        actionHeadingLevel = level;
        sectionRootTitle = stripInlineMarkdown(headingText).replace(/:+\s*$/, "");
        currentSectionTitle = sectionRootTitle;
      } else if (inActionSection && level <= actionHeadingLevel) {
        inActionSection = false;
      } else if (inActionSection && level > actionHeadingLevel && !isNonActionHeading(headingText)) {
        const cleanSub = stripInlineMarkdown(headingText).replace(/:+\s*$/, "");
        pendingSubheading = {
          title: cleanSub,
          parentSection: sectionRootTitle,
          bodyLines: [],
          hadChildren: false,
        };
        currentSectionTitle = cleanSub;
      } else if (isNonActionHeading(headingText)) {
        inActionSection = false;
      }
      continue;
    }

    // Markdown table: parse inside an action section, or anywhere if the table has an actionable column
    if (i + 1 < lines.length && isMarkdownTableSeparator(lines[i + 1])) {
      const headerCells = splitMarkdownTableRow(line);
      if (headerCells) {
        const hasActionableCol = headerCells.some((h) => ACTIONABLE_TABLE_HEADER_RE.test(h));
        if (inActionSection || hasActionableCol) {
          flushActive();
          const priorityCol = headerCells.findIndex((h) => PRIORITY_TABLE_HEADER_RE.test(h));
          const actionCol = headerCells.findIndex((h) => ACTIONABLE_TABLE_HEADER_RE.test(h));
          const tableSection = inActionSection ? currentSectionTitle : "Recommendations";

          i += 2; // Skip header & separator rows
          while (i < lines.length) {
            const rowCells = splitMarkdownTableRow(lines[i]);
            if (!rowCells) {
              i -= 1;
              break;
            }
            const priorityOverride =
              priorityCol >= 0 && rowCells[priorityCol]
                ? parseTablePriority(rowCells[priorityCol])
                : undefined;

            // Choose primary label (first non-priority, non-action column, else first non-empty)
            let primaryIdx = rowCells.findIndex(
              (c, idx) => idx !== priorityCol && idx !== actionCol && stripInlineMarkdown(c).length > 0
            );
            if (primaryIdx === -1) {
              primaryIdx = rowCells.findIndex((c) => stripInlineMarkdown(c).length > 0);
            }
            if (primaryIdx >= 0) {
              const primaryText = stripInlineMarkdown(rowCells[primaryIdx]);
              const detailParts: string[] = [];
              for (let col = 0; col < rowCells.length; col++) {
                if (col === primaryIdx || col === priorityCol) continue;
                const val = rowCells[col]?.trim();
                if (!val) continue;
                const colLabel = stripInlineMarkdown(headerCells[col] ?? "");
                detailParts.push(colLabel ? `${colLabel}: ${val}` : val);
              }
              const rawRow =
                detailParts.length > 0
                  ? `**${primaryText}** — ${detailParts.join(" · ")}`
                  : primaryText;
              if (rawRow.length >= 6) {
                results.push({
                  raw: rawRow,
                  sectionTitle: tableSection,
                  priorityOverride,
                });
                if (pendingSubheading) pendingSubheading.hadChildren = true;
              }
            }
            i += 1;
          }
          continue;
        }
      }
    }

    // Bold standalone lead-in line like `**Suggested Actions:**` or `**Next Steps**`
    const boldHeadingMatch = trimmed.match(/^\*\*([^*]{3,80})\*\*:?\s*$/);
    if (boldHeadingMatch) {
      if (isActionHeading(boldHeadingMatch[1])) {
        flushActive();
        flushPendingSubheading();
        inActionSection = true;
        actionHeadingLevel = 4;
        currentSectionTitle = stripInlineMarkdown(boldHeadingMatch[1]).replace(/:+\s*$/, "");
        continue;
      }
      if (inActionSection && !activeItemLines) {
        // Bold sub-label inside an action section (e.g. `**High Priority**`) stays in section
        continue;
      }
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
      flushPendingSubheading();
      inActionSection = true;
      actionHeadingLevel = 4;
      currentSectionTitle = stripInlineMarkdown(trimmed).replace(/:+\s*$/, "");
      continue;
    }

    if (
      !inActionSection &&
      !trimmed.startsWith("-") &&
      !trimmed.startsWith("*") &&
      !trimmed.startsWith("+") &&
      RECOMMENDATION_INTRO_RE.test(trimmed) &&
      trimmed.length <= 220
    ) {
      sawRecommendationIntro = true;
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
        flushActive();
        continue;
      }

      if (activeItemLines && indent > activeItemIndent) {
        // Indented continuation paragraph for the current bullet
        activeItemLines.push(`  ${trimmed}`);
        continue;
      }

      if (pendingSubheading && !pendingSubheading.hadChildren) {
        pendingSubheading.bodyLines.push(trimmed);
        continue;
      }

      // Non-indented prose after items ends the action list section (unless it's a brief callout)
      if (results.length > 0 && !activeItemLines && !trimmed.startsWith("**")) {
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
  flushPendingSubheading();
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
      const priority = item.priorityOverride ?? detectPriority(item.raw, item.sectionTitle);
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

      if (actions.length >= 50) {
        return actions;
      }
    }
  }

  return actions;
}
