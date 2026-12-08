import { useState } from "react";
import Markdown from "react-markdown";
import remarkGfm from "remark-gfm";
import { Check, Copy, ExternalLink } from "lucide-react";

function hasControlCharsOrBackslash(value: string): boolean {
  if (value.includes("\\")) return true;
  for (let i = 0; i < value.length; i += 1) {
    const code = value.charCodeAt(i);
    if (code < 0x20 || code === 0x7f) return true;
  }
  return false;
}

function isSafeLinkHref(href?: string): boolean {
  if (!href) return false;
  const trimmed = href.trim();
  if (!trimmed || hasControlCharsOrBackslash(trimmed)) return false;
  const lower = trimmed.toLowerCase();
  if (lower.startsWith("https://") || lower.startsWith("http://") || lower.startsWith("mailto:")) {
    return true;
  }
  if (lower.startsWith("#")) {
    return true;
  }
  if (lower.startsWith("/") && !lower.startsWith("//")) {
    // Prevent agent-generated Markdown links from targeting authenticated API endpoints
    if (lower === "/api" || lower.startsWith("/api/")) {
      return false;
    }
    return true;
  }
  return false;
}

function isSafeInlineImageSrc(src?: string): boolean {
  if (!src) return false;
  const trimmed = src.trim();
  if (!trimmed || hasControlCharsOrBackslash(trimmed)) return false;
  const lower = trimmed.toLowerCase();
  if (lower.startsWith("data:image/")) {
    // Reject inline SVG data URIs
    return !lower.startsWith("data:image/svg+xml");
  }
  if (lower.startsWith("/") && !lower.startsWith("//")) {
    return lower !== "/api" && !lower.startsWith("/api/");
  }
  return false;
}

export function MarkdownContent({ content }: { content: string }) {
  return (
    <div className="space-y-2.5 text-sm leading-relaxed text-zinc-100">
      <Markdown
        remarkPlugins={[remarkGfm]}
        components={{
          h1: ({ children }) => (
            <h1 className="mt-3 text-base font-semibold text-zinc-50 border-b border-zinc-800 pb-1">
              {children}
            </h1>
          ),
          h2: ({ children }) => (
            <h2 className="mt-3 text-sm font-semibold text-zinc-100">{children}</h2>
          ),
          h3: ({ children }) => (
            <h3 className="mt-2 text-xs font-semibold uppercase tracking-wide text-zinc-300">
              {children}
            </h3>
          ),
          p: ({ children }) => <p className="leading-relaxed text-zinc-200">{children}</p>,
          ul: ({ children }) => (
            <ul className="list-disc space-y-1 pl-5 text-zinc-200">{children}</ul>
          ),
          ol: ({ children }) => (
            <ol className="list-decimal space-y-1 pl-5 text-zinc-200">{children}</ol>
          ),
          li: ({ children }) => <li className="leading-relaxed">{children}</li>,
          a: ({ href, children }) =>
            isSafeLinkHref(href) ? (
              <a
                href={href}
                target="_blank"
                rel="noopener noreferrer"
                className="text-amber-400 underline decoration-amber-500/40 hover:text-amber-300"
              >
                {children}
              </a>
            ) : (
              <span className="text-zinc-400">{children}</span>
            ),
          img: ({ src, alt }) => {
            if (isSafeInlineImageSrc(src)) {
              return (
                <img
                  src={src}
                  alt={alt ?? ""}
                  loading="lazy"
                  referrerPolicy="no-referrer"
                  className="max-h-80 max-w-full rounded-md border border-zinc-800"
                />
              );
            }
            if (isSafeLinkHref(src)) {
              return (
                <a
                  href={src}
                  target="_blank"
                  rel="noopener noreferrer"
                  className="inline-flex items-center gap-1 rounded border border-zinc-800 bg-zinc-900/70 px-2 py-0.5 text-xs text-amber-300 hover:border-amber-500/50"
                  title="External image blocked from auto-loading to prevent tracking beacons"
                >
                  <ExternalLink className="h-3 w-3" />
                  <span>{alt?.trim() || "External image"}</span>
                </a>
              );
            }
            return <span className="text-xs text-zinc-500">[{alt?.trim() || "image"}]</span>;
          },
          blockquote: ({ children }) => (
            <blockquote className="border-l-2 border-amber-500/50 pl-3 text-zinc-400 italic">
              {children}
            </blockquote>
          ),
          table: ({ children }) => (
            <div className="overflow-x-auto rounded-md border border-zinc-800">
              <table className="w-full border-collapse text-left text-xs">{children}</table>
            </div>
          ),
          thead: ({ children }) => (
            <thead className="bg-zinc-900/90 text-zinc-300">{children}</thead>
          ),
          th: ({ children }) => (
            <th className="border-b border-zinc-800 px-3 py-1.5 font-medium">{children}</th>
          ),
          td: ({ children }) => (
            <td className="border-b border-zinc-800/60 px-3 py-1.5 text-zinc-300">{children}</td>
          ),
          code: ({ className, children }) => {
            const text = String(children).replace(/\n$/, "");
            const isBlock = Boolean(className) || text.includes("\n");
            if (!isBlock) {
              return (
                <code className="rounded bg-zinc-800/90 px-1.5 py-0.5 font-mono text-[12px] text-amber-200">
                  {text}
                </code>
              );
            }
            const lang = className?.replace(/^language-/, "") ?? "";
            return <CodeBlock lang={lang} code={text} />;
          },
          pre: ({ children }) => <>{children}</>,
        }}
      >
        {content}
      </Markdown>
    </div>
  );
}

function CodeBlock({ lang, code }: { lang: string; code: string }) {
  const [copied, setCopied] = useState(false);

  const handleCopy = async () => {
    try {
      await navigator.clipboard.writeText(code);
      setCopied(true);
      window.setTimeout(() => setCopied(false), 1500);
    } catch {
      // Clipboard API unavailable (non-HTTPS or permission denied)
    }
  };

  return (
    <div className="my-2 overflow-hidden rounded-lg border border-zinc-800 bg-zinc-950">
      <div className="flex items-center justify-between border-b border-zinc-800/80 bg-zinc-900/70 px-3 py-1 text-[11px] text-zinc-400">
        <span className="font-mono">{lang || "code"}</span>
        <button
          type="button"
          onClick={() => void handleCopy()}
          className="inline-flex items-center gap-1 rounded px-1.5 py-0.5 text-zinc-400 hover:bg-zinc-800 hover:text-zinc-200"
        >
          {copied ? <Check className="h-3 w-3 text-emerald-400" /> : <Copy className="h-3 w-3" />}
          {copied ? "Copied" : "Copy"}
        </button>
      </div>
      <pre className="overflow-x-auto p-3 font-mono text-xs leading-relaxed text-zinc-200">
        <code>{code}</code>
      </pre>
    </div>
  );
}
