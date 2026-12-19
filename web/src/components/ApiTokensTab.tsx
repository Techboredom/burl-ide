import { useCallback, useEffect, useState, type FormEvent } from "react";
import {
  AlertCircle,
  Check,
  Copy,
  KeyRound,
  Loader2,
  Lock,
  Plus,
  RefreshCw,
  Trash2,
} from "lucide-react";
import { api } from "../api";
import type { ApiTokenPublic, MeResponse } from "../types";

interface Props {
  me: MeResponse | null;
}

export function ApiTokensTab({ me }: Props) {
  const [tokens, setTokens] = useState<ApiTokenPublic[]>([]);
  const [loading, setLoading] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [name, setName] = useState("");
  const [expiresDays, setExpiresDays] = useState("90");
  const [creating, setCreating] = useState(false);
  const [newPlaintext, setNewPlaintext] = useState<{ name: string; value: string } | null>(null);
  const [copied, setCopied] = useState(false);

  // Local account password change
  const canChangeLocalPassword =
    Boolean(me?.user.user_id) && (me?.auth_source === "local" || Boolean(me?.has_password));
  const [currentPassword, setCurrentPassword] = useState("");
  const [newPassword, setNewPassword] = useState("");
  const [confirmPassword, setConfirmPassword] = useState("");
  const [pwSaving, setPwSaving] = useState(false);
  const [pwError, setPwError] = useState<string | null>(null);
  const [pwSuccess, setPwSuccess] = useState<string | null>(null);

  const handleChangePassword = async (e: FormEvent) => {
    e.preventDefault();
    setPwError(null);
    setPwSuccess(null);
    if (newPassword.length < 8) {
      setPwError("New password must be at least 8 characters long.");
      return;
    }
    if (newPassword !== confirmPassword) {
      setPwError("New password and confirmation do not match.");
      return;
    }
    setPwSaving(true);
    try {
      await api.changeMyPassword(currentPassword, newPassword);
      setCurrentPassword("");
      setNewPassword("");
      setConfirmPassword("");
      setPwSuccess("Password updated successfully.");
    } catch (err) {
      setPwError(err instanceof Error ? err.message : "Failed to update password");
    } finally {
      setPwSaving(false);
    }
  };

  const loadTokens = useCallback(async () => {
    setLoading(true);
    setError(null);
    try {
      const list = await api.listMyTokens();
      setTokens(list);
    } catch (err) {
      setError(err instanceof Error ? err.message : "Failed to load Personal Access Tokens");
    } finally {
      setLoading(false);
    }
  }, []);

  useEffect(() => {
    void loadTokens();
  }, [loadTokens]);

  const handleCreate = async (e: FormEvent) => {
    e.preventDefault();
    if (!name.trim()) return;
    setCreating(true);
    setError(null);
    try {
      const parsedDays = expiresDays.trim() ? Number.parseInt(expiresDays.trim(), 10) : undefined;
      const res = await api.createMyToken({
        name: name.trim(),
        expires_in_days: parsedDays && parsedDays > 0 ? parsedDays : undefined,
      });
      setNewPlaintext({ name: res.token.name, value: res.plaintext });
      setCopied(false);
      setName("");
      await loadTokens();
    } catch (err) {
      setError(err instanceof Error ? err.message : "Failed to create token");
    } finally {
      setCreating(false);
    }
  };

  const handleRevoke = async (id: string) => {
    setError(null);
    try {
      await api.revokeMyToken(id);
      await loadTokens();
    } catch (err) {
      setError(err instanceof Error ? err.message : "Failed to revoke token");
    }
  };

  const handleCopy = async () => {
    if (!newPlaintext) return;
    try {
      await navigator.clipboard.writeText(newPlaintext.value);
      setCopied(true);
      window.setTimeout(() => setCopied(false), 2000);
    } catch {
      // ignore clipboard errors
    }
  };

  return (
    <div className="space-y-4">
      {canChangeLocalPassword && (
        <form
          onSubmit={handleChangePassword}
          className="rounded-xl border border-zinc-800 bg-zinc-950/60 p-4 space-y-3"
        >
          <div>
            <h3 className="flex items-center gap-1.5 text-sm font-semibold text-zinc-100">
              <Lock className="h-4 w-4 text-amber-400" />
              {me?.has_password ? "Change Account Password" : "Set Local Account Password"}
            </h3>
            <p className="mt-0.5 text-xs text-zinc-400">
              {me?.has_password
                ? "Update your local database password used for username & password sign-in."
                : "Set a password on your local account so you can sign in without a token."}
            </p>
          </div>
          <div className="grid grid-cols-1 gap-2 sm:grid-cols-3">
            {me?.has_password && (
              <input
                type="password"
                value={currentPassword}
                onChange={(e) => setCurrentPassword(e.target.value)}
                placeholder="Current password"
                autoComplete="current-password"
                className="rounded-md border border-zinc-800 bg-zinc-900 px-2.5 py-1.5 text-xs text-zinc-100 placeholder-zinc-500 focus:border-amber-500/70 focus:outline-none"
              />
            )}
            <input
              type="password"
              value={newPassword}
              onChange={(e) => setNewPassword(e.target.value)}
              placeholder="New password (min 8 chars)"
              autoComplete="new-password"
              className="rounded-md border border-zinc-800 bg-zinc-900 px-2.5 py-1.5 text-xs text-zinc-100 placeholder-zinc-500 focus:border-amber-500/70 focus:outline-none"
            />
            <input
              type="password"
              value={confirmPassword}
              onChange={(e) => setConfirmPassword(e.target.value)}
              placeholder="Confirm new password"
              autoComplete="new-password"
              className="rounded-md border border-zinc-800 bg-zinc-900 px-2.5 py-1.5 text-xs text-zinc-100 placeholder-zinc-500 focus:border-amber-500/70 focus:outline-none"
            />
          </div>
          {pwError && <p className="text-xs text-rose-400">{pwError}</p>}
          {pwSuccess && <p className="text-xs text-emerald-400">{pwSuccess}</p>}
          <div className="flex justify-end">
            <button
              type="submit"
              disabled={pwSaving || !newPassword || (Boolean(me?.has_password) && !currentPassword)}
              className="inline-flex items-center gap-1.5 rounded-md bg-amber-500 px-3 py-1.5 text-xs font-semibold text-zinc-950 hover:bg-amber-400 disabled:opacity-50"
            >
              {pwSaving && <Loader2 className="h-3 w-3 animate-spin" />}
              {me?.has_password ? "Update Password" : "Set Password"}
            </button>
          </div>
        </form>
      )}

      <div className="rounded-xl border border-zinc-800 bg-zinc-950/60 p-4 space-y-3">
        <div className="flex items-start justify-between gap-2">
          <div>
            <h3 className="flex items-center gap-1.5 text-sm font-semibold text-zinc-100">
              <KeyRound className="h-4 w-4 text-amber-400" />
              Personal Access Tokens (PATs)
            </h3>
            <p className="mt-0.5 text-xs text-zinc-400">
              Use PATs with the <code className="font-mono text-zinc-300">burl</code> CLI (
              <code className="font-mono text-zinc-300">BURL_TOKEN</code>) or REST API. Tokens
              inherit your current RBAC role (
              <span className="font-medium text-amber-300">{me?.user.role ?? "user"}</span>) and are
              stored only as SHA-256 hashes.
            </p>
          </div>
          <button
            type="button"
            onClick={() => void loadTokens()}
            className="rounded-lg border border-zinc-800 bg-zinc-900 p-1.5 text-zinc-400 hover:border-zinc-700 hover:text-zinc-200"
            title="Refresh tokens"
          >
            <RefreshCw className={`h-3.5 w-3.5 ${loading ? "animate-spin" : ""}`} />
          </button>
        </div>

        <form onSubmit={handleCreate} className="grid grid-cols-1 gap-2 sm:grid-cols-12">
          <input
            type="text"
            value={name}
            onChange={(e) => setName(e.target.value)}
            placeholder="Token label (e.g. Laptop CLI, CI Pipeline)"
            className="sm:col-span-7 rounded-lg border border-zinc-800 bg-zinc-900 px-3 py-1.5 text-xs text-zinc-100 placeholder-zinc-500 focus:border-amber-500/70 focus:outline-none"
          />
          <input
            type="number"
            min={1}
            max={3650}
            value={expiresDays}
            onChange={(e) => setExpiresDays(e.target.value)}
            placeholder="Days (blank = never)"
            title="Expiration in days (leave blank for non-expiring)"
            className="sm:col-span-2 rounded-lg border border-zinc-800 bg-zinc-900 px-2.5 py-1.5 font-mono text-xs text-zinc-100 placeholder-zinc-500 focus:border-amber-500/70 focus:outline-none"
          />
          <button
            type="submit"
            disabled={creating || !name.trim()}
            className="sm:col-span-3 inline-flex items-center justify-center gap-1.5 rounded-lg bg-amber-500 px-3 py-1.5 text-xs font-semibold text-zinc-950 hover:bg-amber-400 disabled:opacity-50"
          >
            {creating ? (
              <Loader2 className="h-3.5 w-3.5 animate-spin" />
            ) : (
              <Plus className="h-3.5 w-3.5" />
            )}
            Create Token
          </button>
        </form>

        {newPlaintext && (
          <div className="rounded-lg border border-emerald-700/70 bg-emerald-950/40 p-3 space-y-2">
            <div className="flex items-center justify-between gap-2">
              <span className="text-xs font-semibold text-emerald-300">
                Token created: {newPlaintext.name} — copy now, it will never be shown again!
              </span>
              <button
                type="button"
                onClick={() => setNewPlaintext(null)}
                className="text-[11px] text-zinc-400 hover:text-zinc-200"
              >
                Dismiss
              </button>
            </div>
            <div className="flex items-center gap-2">
              <code className="min-w-0 flex-1 overflow-x-auto rounded border border-emerald-800/70 bg-zinc-950 px-2.5 py-1.5 font-mono text-xs text-emerald-200 select-all">
                {newPlaintext.value}
              </code>
              <button
                type="button"
                onClick={() => void handleCopy()}
                className="inline-flex shrink-0 items-center gap-1 rounded-lg border border-emerald-700/70 bg-emerald-900/50 px-2.5 py-1.5 text-xs font-medium text-emerald-200 hover:bg-emerald-800/60"
              >
                {copied ? <Check className="h-3.5 w-3.5" /> : <Copy className="h-3.5 w-3.5" />}
                {copied ? "Copied" : "Copy"}
              </button>
            </div>
          </div>
        )}

        {error && (
          <div className="flex items-center gap-2 rounded-lg border border-rose-800/80 bg-rose-950/50 px-3 py-2 text-xs text-rose-200">
            <AlertCircle className="h-3.5 w-3.5 shrink-0" />
            <span>{error}</span>
          </div>
        )}
      </div>

      {/* Existing Tokens List */}
      <div className="space-y-2">
        {loading && tokens.length === 0 ? (
          <div className="flex items-center justify-center py-8 text-xs text-zinc-500">
            <Loader2 className="mr-2 h-4 w-4 animate-spin" />
            Loading tokens…
          </div>
        ) : tokens.length === 0 ? (
          <div className="rounded-xl border border-dashed border-zinc-800 px-4 py-8 text-center text-xs text-zinc-500">
            No Personal Access Tokens created yet.
          </div>
        ) : (
          tokens.map((tok) => {
            const revoked = Boolean(tok.revoked_at);
            const expired = Boolean(tok.expires_at && new Date(tok.expires_at).getTime() < Date.now());
            return (
              <div
                key={tok.id}
                className={`flex items-center justify-between gap-3 rounded-lg border px-3.5 py-2.5 ${
                  revoked || expired
                    ? "border-zinc-800/60 bg-zinc-950/40 opacity-65"
                    : "border-zinc-800 bg-zinc-900/60"
                }`}
              >
                <div className="min-w-0 flex-1 space-y-1">
                  <div className="flex flex-wrap items-center gap-2">
                    <span className="text-xs font-semibold text-zinc-100">{tok.name}</span>
                    <code className="rounded bg-zinc-950 px-1.5 py-0.5 font-mono text-[10px] text-amber-300">
                      {tok.token_prefix}…
                    </code>
                    {revoked && (
                      <span className="rounded border border-rose-800/60 bg-rose-950/50 px-1.5 py-0.5 text-[10px] font-medium text-rose-300">
                        revoked
                      </span>
                    )}
                    {!revoked && expired && (
                      <span className="rounded border border-amber-800/60 bg-amber-950/50 px-1.5 py-0.5 text-[10px] font-medium text-amber-300">
                        expired
                      </span>
                    )}
                  </div>
                  <div className="flex flex-wrap items-center gap-x-3 gap-y-0.5 font-mono text-[10px] text-zinc-500">
                    <span>created {new Date(tok.created_at).toLocaleDateString()}</span>
                    {tok.last_used_at && (
                      <span>last used {new Date(tok.last_used_at).toLocaleString()}</span>
                    )}
                    {tok.expires_at && (
                      <span>expires {new Date(tok.expires_at).toLocaleDateString()}</span>
                    )}
                  </div>
                </div>
                {!revoked && (
                  <button
                    type="button"
                    onClick={() => void handleRevoke(tok.id)}
                    className="inline-flex items-center gap-1 rounded-md border border-zinc-800 bg-zinc-950 px-2.5 py-1 text-[11px] font-medium text-zinc-400 hover:border-rose-800/70 hover:text-rose-300"
                  >
                    <Trash2 className="h-3 w-3" />
                    Revoke
                  </button>
                )}
              </div>
            );
          })
        )}
      </div>
    </div>
  );
}
