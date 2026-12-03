import type { AgentKind } from "../types";

export interface JobTemplate {
  id: string;
  name: string;
  agent: AgentKind;
  prompt: string;
  model?: string;
  max_turns?: number;
  max_cost_usd?: number;
  require_approval?: boolean;
}

const TEMPLATES_KEY = "burl_job_templates_v1";

export const DEFAULT_TEMPLATES: JobTemplate[] = [
  {
    id: "tpl-review-diff",
    name: "Codebase Audit & Summary",
    agent: "native",
    prompt:
      "Inspect this repository's architecture, key modules, and test setup. Produce a concise Markdown summary of findings and any potential risks.",
    max_turns: 12,
    max_cost_usd: 1.0,
    require_approval: false,
  },
  {
    id: "tpl-fix-tests",
    name: "Run & Fix Failing Tests",
    agent: "native",
    prompt:
      "Run the project test suite, diagnose any failing tests, apply minimal surgical fixes, and re-run tests to confirm everything passes.",
    max_turns: 20,
    max_cost_usd: 2.0,
    require_approval: true,
  },
  {
    id: "tpl-shell-check",
    name: "Quick Repo Health Check (Shell)",
    agent: "custom-shell",
    prompt: "git status -sb && ls -la",
  },
];

export function loadJobTemplates(): JobTemplate[] {
  try {
    const raw = localStorage.getItem(TEMPLATES_KEY);
    if (!raw) return DEFAULT_TEMPLATES;
    const parsed = JSON.parse(raw);
    if (!Array.isArray(parsed)) return DEFAULT_TEMPLATES;
    return parsed as JobTemplate[];
  } catch {
    return DEFAULT_TEMPLATES;
  }
}

export function saveJobTemplates(templates: JobTemplate[]): void {
  try {
    localStorage.setItem(TEMPLATES_KEY, JSON.stringify(templates));
  } catch {
    // ignore quota errors
  }
}
