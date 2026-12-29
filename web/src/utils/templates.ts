import type { AgentKind, JobVisibility } from "../types";

export interface JobTemplate {
  id: string;
  name: string;
  description?: string | null;
  agent: AgentKind;
  prompt: string;
  model?: string | null;
  max_turns?: number | null;
  max_cost_usd?: number | null;
  thinking_token_budget?: number | null;
  orchestrator_model?: string | null;
  orchestrator_thinking_token_budget?: number | null;
  system_prompt?: string | null;
  system_prompt_replace?: boolean;
  auto_spawn_jobs?: boolean;
  auto_spawn_max_depth?: number | null;
  auto_spawn_max_children?: number | null;
  require_approval?: boolean;
  visibility?: JobVisibility;
}

const TEMPLATES_KEY = "burl_job_templates_v1";

export const DEFAULT_TEMPLATES: JobTemplate[] = [
  {
    id: "tpl-review-diff",
    name: "Codebase Audit & Summary",
    agent: "native",
    prompt:
      "Inspect this repository's architecture, key modules, and test setup. Produce a concise Markdown summary of findings and any potential risks.",
    max_cost_usd: 1.0,
    require_approval: false,
    visibility: "shared",
  },
  {
    id: "tpl-fix-tests",
    name: "Run & Fix Failing Tests",
    agent: "native",
    prompt:
      "Run the project test suite, diagnose any failing tests, apply minimal surgical fixes, and re-run tests to confirm everything passes.",
    max_cost_usd: 2.0,
    require_approval: true,
    visibility: "shared",
  },
  {
    id: "tpl-shell-check",
    name: "Quick Repo Health Check (Shell)",
    agent: "custom-shell",
    prompt: "git status -sb && ls -la",
    visibility: "shared",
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
