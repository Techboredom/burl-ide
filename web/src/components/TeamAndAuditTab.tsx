import { useCallback, useEffect, useState, type FormEvent } from "react";
import {
  AlertCircle,
  Check,
  Copy,
  Loader2,
  RefreshCw,
  Search,
  Shield,
  UserPlus,
  Users,
} from "lucide-react";
import { api } from "../api";
import type { ControlPlaneAuditEvent, MeResponse, Role, UserRecord } from "../types";

interface Props {
  me: MeResponse | null;
}

const ALL_ROLES: Role[] = ["admin", "operator", "developer", "approver", "viewer"];

export function roleBadgeClass(role: Role): string {
  switch (role) {
    case "admin":
      return "border-rose-700/70 bg-rose-950/60 text-rose-300";
    case "operator":
      return "border-amber-700/70 bg-amber-950/60 text-amber-300";
    case "developer":
      return "border-sky-700/70 bg-sky-950/60 text-sky-300";
    case "approver":
      return "border-emerald-700/70 bg-emerald-950/60 text-emerald-300";
    case "viewer":
      return "border-zinc-700 bg-zinc-800/80 text-zinc-300";
  }
}

export function TeamAndAuditTab({ me }: Props) {
  const canManageUsers = Boolean(me?.permissions.can_manage_users);
  const canManageSystem = Boolean(me?.permissions.can_manage_system);

  const [users, setUsers] = useState<UserRecord[]>([]);
  const [events, setEvents] = useState<ControlPlaneAuditEvent[]>([]);
  const [loading, setLoading] = useState(false);
  const [error, setError] = useState<string | null>(null);

  // Create user form
  const [username, setUsername] = useState("");
  const [displayName, setDisplayName] = useState("");
  const [email, setEmail] = useState("");
  const [role, setRole] = useState<Role>("developer");
  const [createPat, setCreatePat] = useState(true);
  const [creating, setCreating] = useState(false);
  const [mintedPat, setMintedPat] = useState<{ username: string; plaintext: string } | null>(null);
  const [copied, setCopied] = useState(false);

  // Audit filter (debounced 300ms so typing does not fire an API call per keystroke)
  const [actionFilter, setActionFilter] = useState("");
  const [actorFilter, setActorFilter] = useState("");
  const [debouncedActionFilter, setDebouncedActionFilter] = useState("");
  const [debouncedActorFilter, setDebouncedActorFilter] = useState("");

  useEffect(() => {
    const timer = window.setTimeout(() => {
      setDebouncedActionFilter(actionFilter);
      setDebouncedActorFilter(actorFilter);
    }, 300);
    return () => window.clearTimeout(timer);
  }, [actionFilter, actorFilter]);

  const loadAll = useCallback(async () => {
    if (!canManageSystem) return;
    setLoading(true);
    setError(null);
    try {
      const [userList, auditList] = await Promise.all([
        api.listUsers(),
        api.listControlPlaneAuditEvents({
          action: debouncedActionFilter || undefined,
          actor: debouncedActorFilter || undefined,
          limit: 150,
        }),
      ]);
      setUsers(userList);
      setEvents(auditList);
    } catch (err) {
      setError(err instanceof Error ? err.message : "Failed to load team & audit data");
    } finally {
      setLoading(false);
    }
  }, [canManageSystem, debouncedActionFilter, debouncedActorFilter]);

  useEffect(() => {
    void loadAll();
  }, [loadAll]);

  const handleCreateUser = async (e: FormEvent) => {
    e.preventDefault();
    if (!username.trim()) return;
    setCreating(true);
    setError(null);
    try {
      const res = await api.createUser({
        username: username.trim(),
        display_name: displayName.trim() || undefined,
        email: email.trim() || undefined,
        role,
        create_pat: createPat,
        pat_name: "Initial PAT",
      });
      if (res.pat?.plaintext) {
        setMintedPat({ username: res.user.username, plaintext: res.pat.plaintext });
        setCopied(false);
      }
      setUsername("");
      setDisplayName("");
      setEmail("");
      await loadAll();
    } catch (err) {
      setError(err instanceof Error ? err.message : "Failed to create user");
    } finally {
      setCreating(false);
    }
  };

  const handleRoleChange = async (userId: string, nextRole: Role) => {
    setError(null);
    try {
      await api.updateUserRole(userId, { role: nextRole });
      await loadAll();
    } catch (err) {
      setError(err instanceof Error ? err.message : "Failed to update role");
    }
  };

  const handleToggleDisabled = async (u: UserRecord) => {
    setError(null);
    try {
      await api.updateUserRole(u.id, { disabled: !u.disabled });
      await loadAll();
    } catch (err) {
      setError(err instanceof Error ? err.message : "Failed to update account status");
    }
  };

  const handleCopy = async () => {
    if (!mintedPat) return;
    try {
      await navigator.clipboard.writeText(mintedPat.plaintext);
      setCopied(true);
      window.setTimeout(() => setCopied(false), 2000);
    } catch {
      // ignore clipboard errors
    }
  };

  if (!canManageSystem) {
    return (
      <div className="rounded-xl border border-zinc-800 bg-zinc-950/60 p-6 text-center text-xs text-zinc-400">
        Admin or Operator permissions are required to view team members and control-plane audit logs.
      </div>
    );
  }

  return (
    <div className="space-y-5">
      {error && (
        <div className="flex items-center gap-2 rounded-lg border border-rose-800/80 bg-rose-950/50 px-3 py-2 text-xs text-rose-200">
          <AlertCircle className="h-3.5 w-3.5 shrink-0" />
          <span>{error}</span>
        </div>
      )}

      {/* User Management */}
      <div className="rounded-xl border border-zinc-800 bg-zinc-950/60 p-4 space-y-3">
        <div className="flex items-center justify-between gap-2">
          <div>
            <h3 className="flex items-center gap-1.5 text-sm font-semibold text-zinc-100">
              <Users className="h-4 w-4 text-amber-400" />
              Team Roster & RBAC Roles
            </h3>
            <p className="mt-0.5 text-xs text-zinc-400">
              OIDC users are provisioned automatically on first SSO login. Admins can also provision
              local accounts with Personal Access Tokens and adjust roles.
            </p>
          </div>
          <button
            type="button"
            onClick={() => void loadAll()}
            className="rounded-lg border border-zinc-800 bg-zinc-900 p-1.5 text-zinc-400 hover:border-zinc-700 hover:text-zinc-200"
            title="Refresh"
          >
            <RefreshCw className={`h-3.5 w-3.5 ${loading ? "animate-spin" : ""}`} />
          </button>
        </div>

        {canManageUsers && (
          <form onSubmit={handleCreateUser} className="space-y-2 rounded-lg border border-zinc-800/80 bg-zinc-900/50 p-3">
            <div className="flex items-center gap-1.5 text-xs font-medium text-zinc-300">
              <UserPlus className="h-3.5 w-3.5 text-amber-400" />
              Provision User Account
            </div>
            <div className="grid grid-cols-1 gap-2 sm:grid-cols-2">
              <input
                type="text"
                value={username}
                onChange={(e) => setUsername(e.target.value)}
                placeholder="Username (e.g. alice)"
                className="rounded-md border border-zinc-800 bg-zinc-950 px-2.5 py-1.5 text-xs text-zinc-100 placeholder-zinc-500 focus:border-amber-500/70 focus:outline-none"
              />
              <input
                type="text"
                value={displayName}
                onChange={(e) => setDisplayName(e.target.value)}
                placeholder="Display Name (e.g. Alice Rivera)"
                className="rounded-md border border-zinc-800 bg-zinc-950 px-2.5 py-1.5 text-xs text-zinc-100 placeholder-zinc-500 focus:border-amber-500/70 focus:outline-none"
              />
              <input
                type="email"
                value={email}
                onChange={(e) => setEmail(e.target.value)}
                placeholder="Email (optional, used for git commits)"
                className="rounded-md border border-zinc-800 bg-zinc-950 px-2.5 py-1.5 text-xs text-zinc-100 placeholder-zinc-500 focus:border-amber-500/70 focus:outline-none"
              />
              <select
                value={role}
                onChange={(e) => setRole(e.target.value as Role)}
                className="rounded-md border border-zinc-800 bg-zinc-950 px-2.5 py-1.5 text-xs text-zinc-100 focus:border-amber-500/70 focus:outline-none"
              >
                {ALL_ROLES.map((r) => (
                  <option key={r} value={r}>
                    Role: {r}
                  </option>
                ))}
              </select>
            </div>
            <div className="flex flex-wrap items-center justify-between gap-2 pt-1">
              <label className="flex cursor-pointer items-center gap-2 text-xs text-zinc-400">
                <input
                  type="checkbox"
                  checked={createPat}
                  onChange={(e) => setCreatePat(e.target.checked)}
                  className="h-3.5 w-3.5 accent-amber-500"
                />
                Mint initial Personal Access Token for CLI / browser token login
              </label>
              <button
                type="submit"
                disabled={creating || !username.trim()}
                className="inline-flex items-center gap-1.5 rounded-md bg-amber-500 px-3 py-1.5 text-xs font-semibold text-zinc-950 hover:bg-amber-400 disabled:opacity-50"
              >
                {creating && <Loader2 className="h-3 w-3 animate-spin" />}
                Add User
              </button>
            </div>
          </form>
        )}

        {mintedPat && (
          <div className="rounded-lg border border-emerald-700/70 bg-emerald-950/40 p-3 space-y-2">
            <div className="flex items-center justify-between gap-2">
              <span className="text-xs font-semibold text-emerald-300">
                Initial PAT for @{mintedPat.username} — share securely, shown once only:
              </span>
              <button
                type="button"
                onClick={() => setMintedPat(null)}
                className="text-[11px] text-zinc-400 hover:text-zinc-200"
              >
                Dismiss
              </button>
            </div>
            <div className="flex items-center gap-2">
              <code className="min-w-0 flex-1 overflow-x-auto rounded border border-emerald-800/70 bg-zinc-950 px-2.5 py-1.5 font-mono text-xs text-emerald-200 select-all">
                {mintedPat.plaintext}
              </code>
              <button
                type="button"
                onClick={() => void handleCopy()}
                className="inline-flex shrink-0 items-center gap-1 rounded-md border border-emerald-700/70 bg-emerald-900/50 px-2.5 py-1 text-xs font-medium text-emerald-200 hover:bg-emerald-800/60"
              >
                {copied ? <Check className="h-3.5 w-3.5" /> : <Copy className="h-3.5 w-3.5" />}
                {copied ? "Copied" : "Copy"}
              </button>
            </div>
          </div>
        )}

        <div className="space-y-1.5">
          {users.map((u) => (
            <div
              key={u.id}
              className={`flex flex-wrap items-center justify-between gap-2 rounded-lg border px-3 py-2 ${
                u.disabled
                  ? "border-zinc-800/50 bg-zinc-950/40 opacity-60"
                  : "border-zinc-800 bg-zinc-900/60"
              }`}
            >
              <div className="min-w-0 flex-1">
                <div className="flex flex-wrap items-center gap-2">
                  <span className="text-xs font-semibold text-zinc-100">{u.display_name}</span>
                  <span className="font-mono text-[11px] text-zinc-400">@{u.username}</span>
                  {u.oidc_issuer && (
                    <span className="rounded border border-sky-800/60 bg-sky-950/50 px-1.5 py-0.5 text-[10px] text-sky-300">
                      OIDC
                    </span>
                  )}
                  {u.disabled && (
                    <span className="rounded border border-rose-800/60 bg-rose-950/50 px-1.5 py-0.5 text-[10px] text-rose-300">
                      disabled
                    </span>
                  )}
                </div>
                <div className="mt-0.5 flex flex-wrap items-center gap-x-3 font-mono text-[10px] text-zinc-500">
                  {u.email && <span>{u.email}</span>}
                  <span>
                    last login: {u.last_login_at ? new Date(u.last_login_at).toLocaleString() : "never"}
                  </span>
                </div>
              </div>

              <div className="flex items-center gap-2">
                {canManageUsers ? (
                  <>
                    <select
                      value={u.role}
                      onChange={(e) => void handleRoleChange(u.id, e.target.value as Role)}
                      className="rounded-md border border-zinc-700 bg-zinc-950 px-2 py-1 text-[11px] font-medium text-zinc-200 focus:border-amber-500/70 focus:outline-none"
                    >
                      {ALL_ROLES.map((r) => (
                        <option key={r} value={r}>
                          {r}
                        </option>
                      ))}
                    </select>
                    <button
                      type="button"
                      onClick={() => void handleToggleDisabled(u)}
                      className="rounded-md border border-zinc-800 bg-zinc-950 px-2 py-1 text-[11px] text-zinc-400 hover:border-zinc-700 hover:text-zinc-200"
                    >
                      {u.disabled ? "Enable" : "Disable"}
                    </button>
                  </>
                ) : (
                  <span
                    className={`rounded border px-2 py-0.5 font-mono text-[10px] uppercase ${roleBadgeClass(u.role)}`}
                  >
                    {u.role}
                  </span>
                )}
              </div>
            </div>
          ))}
        </div>
      </div>

      {/* Control-Plane Security & RBAC Audit Log */}
      <div className="rounded-xl border border-zinc-800 bg-zinc-950/60 p-4 space-y-3">
        <div>
          <h3 className="flex items-center gap-1.5 text-sm font-semibold text-zinc-100">
            <Shield className="h-4 w-4 text-emerald-400" />
            Control-Plane Audit Log
          </h3>
          <p className="mt-0.5 text-xs text-zinc-400">
            Append-only ledger of SSO/token logins, PAT lifecycle, role changes, HITL approvals,
            cancellations, terminal attaches, and Git pushes.
          </p>
        </div>

        <div className="grid grid-cols-1 gap-2 sm:grid-cols-2">
          <div className="relative">
            <Search className="pointer-events-none absolute left-2.5 top-1/2 h-3.5 w-3.5 -translate-y-1/2 text-zinc-500" />
            <input
              type="text"
              value={actionFilter}
              onChange={(e) => setActionFilter(e.target.value)}
              placeholder="Filter action (e.g. auth., user., job., git.)"
              className="w-full rounded-md border border-zinc-800 bg-zinc-900 py-1.5 pl-8 pr-2.5 text-xs text-zinc-100 placeholder-zinc-500 focus:border-amber-500/70 focus:outline-none"
            />
          </div>
          <input
            type="text"
            value={actorFilter}
            onChange={(e) => setActorFilter(e.target.value)}
            placeholder="Filter actor name…"
            className="w-full rounded-md border border-zinc-800 bg-zinc-900 px-2.5 py-1.5 text-xs text-zinc-100 placeholder-zinc-500 focus:border-amber-500/70 focus:outline-none"
          />
        </div>

        <div className="max-h-80 overflow-y-auto space-y-1.5 pr-1">
          {events.length === 0 ? (
            <div className="py-6 text-center text-xs text-zinc-500">
              No control-plane audit events match your filter.
            </div>
          ) : (
            events.map((ev) => (
              <div
                key={ev.id}
                className="rounded-lg border border-zinc-800/80 bg-zinc-900/50 px-3 py-2 text-xs"
              >
                <div className="flex flex-wrap items-center justify-between gap-2">
                  <div className="flex flex-wrap items-center gap-1.5">
                    <code className="rounded bg-zinc-950 px-1.5 py-0.5 font-mono text-[10px] text-amber-300">
                      {ev.action}
                    </code>
                    {ev.actor_name && (
                      <span className="font-medium text-zinc-200">{ev.actor_name}</span>
                    )}
                    {ev.actor_role && (
                      <span
                        className={`rounded border px-1.5 py-0.5 font-mono text-[9px] uppercase ${roleBadgeClass(ev.actor_role)}`}
                      >
                        {ev.actor_role}
                      </span>
                    )}
                  </div>
                  <span className="font-mono text-[10px] text-zinc-500">
                    {new Date(ev.ts).toLocaleString()}
                    {ev.ip_address ? ` · ${ev.ip_address}` : ""}
                  </span>
                </div>
                <p className="mt-1 text-[11px] text-zinc-300">{ev.summary}</p>
              </div>
            ))
          )}
        </div>
      </div>
    </div>
  );
}
