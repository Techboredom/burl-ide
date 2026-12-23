import { useCallback, useEffect, useState, type FormEvent } from "react";
import {
  AlertCircle,
  Check,
  CheckCircle2,
  ChevronDown,
  ChevronRight,
  Copy,
  KeyRound,
  Loader2,
  Network,
  RefreshCw,
  Search,
  Shield,
  Trash2,
  UserPlus,
  Users,
  XCircle,
} from "lucide-react";
import { api } from "../api";
import type {
  ControlPlaneAuditEvent,
  LdapConfigPublic,
  LdapTestResult,
  MeResponse,
  Role,
  UpsertLdapConfigRequest,
  UserRecord,
} from "../types";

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

function parseGroupCsv(raw: string): string[] {
  return raw
    .split(",")
    .map((s) => s.trim())
    .filter(Boolean);
}

export function TeamAndAuditTab({ me }: Props) {
  const canManageUsers = Boolean(me?.permissions.can_manage_users);
  const canManageSystem = Boolean(me?.permissions.can_manage_system);

  const [users, setUsers] = useState<UserRecord[]>([]);
  const [events, setEvents] = useState<ControlPlaneAuditEvent[]>([]);
  const [loading, setLoading] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [notice, setNotice] = useState<string | null>(null);

  // Create user form
  const [username, setUsername] = useState("");
  const [displayName, setDisplayName] = useState("");
  const [email, setEmail] = useState("");
  const [password, setPassword] = useState("");
  const [role, setRole] = useState<Role>("developer");
  const [createPat, setCreatePat] = useState(false);
  const [creating, setCreating] = useState(false);
  const [mintedPat, setMintedPat] = useState<{ username: string; plaintext: string } | null>(null);
  const [copied, setCopied] = useState(false);

  // Inline password reset for existing local user
  const [pwEditUserId, setPwEditUserId] = useState<string | null>(null);
  const [pwEditValue, setPwEditValue] = useState("");
  const [pwEditBusy, setPwEditBusy] = useState(false);

  // LDAP settings form (Admin)
  const [ldapMeta, setLdapMeta] = useState<LdapConfigPublic | null>(null);
  const [ldapEnabled, setLdapEnabled] = useState(false);
  const [ldapUrl, setLdapUrl] = useState("");
  const [ldapStartTls, setLdapStartTls] = useState(false);
  const [ldapSkipVerify, setLdapSkipVerify] = useState(false);
  const [ldapBindDn, setLdapBindDn] = useState("");
  const [ldapBindPassword, setLdapBindPassword] = useState("");
  const [ldapClearBindPassword, setLdapClearBindPassword] = useState(false);
  const [ldapUserBaseDn, setLdapUserBaseDn] = useState("");
  const [ldapUserFilter, setLdapUserFilter] = useState(
    "(&(objectClass=person)(|(uid={username})(sAMAccountName={username})(mail={username})))"
  );
  const [ldapUserDnTemplate, setLdapUserDnTemplate] = useState("");
  const [ldapUsernameAttr, setLdapUsernameAttr] = useState("uid");
  const [ldapDisplayNameAttr, setLdapDisplayNameAttr] = useState("cn");
  const [ldapEmailAttr, setLdapEmailAttr] = useState("mail");
  const [ldapGroupAttr, setLdapGroupAttr] = useState("memberOf");
  const [ldapGroupBaseDn, setLdapGroupBaseDn] = useState("");
  const [ldapGroupFilter, setLdapGroupFilter] = useState(
    "(|(member={dn})(uniqueMember={dn})(memberUid={username}))"
  );
  const [ldapAdminGroups, setLdapAdminGroups] = useState("");
  const [ldapOperatorGroups, setLdapOperatorGroups] = useState("");
  const [ldapDeveloperGroups, setLdapDeveloperGroups] = useState("");
  const [ldapApproverGroups, setLdapApproverGroups] = useState("");
  const [ldapViewerGroups, setLdapViewerGroups] = useState("");
  const [ldapDefaultRole, setLdapDefaultRole] = useState<Role>("developer");
  const [ldapCaCertPem, setLdapCaCertPem] = useState("");
  const [ldapClearCaCert, setLdapClearCaCert] = useState(false);
  const [ldapAdvancedOpen, setLdapAdvancedOpen] = useState(false);
  const [ldapSaving, setLdapSaving] = useState(false);
  const [ldapTesting, setLdapTesting] = useState(false);
  const [ldapTestUsername, setLdapTestUsername] = useState("");
  const [ldapTestResult, setLdapTestResult] = useState<LdapTestResult | null>(null);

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

  const hydrateLdap = (cfg: LdapConfigPublic) => {
    setLdapMeta(cfg);
    setLdapEnabled(cfg.enabled);
    setLdapUrl(cfg.url);
    setLdapStartTls(cfg.start_tls);
    setLdapSkipVerify(cfg.insecure_skip_verify);
    setLdapBindDn(cfg.bind_dn ?? "");
    setLdapBindPassword("");
    setLdapClearBindPassword(false);
    setLdapUserBaseDn(cfg.user_base_dn);
    setLdapUserFilter(cfg.user_filter);
    setLdapUserDnTemplate(cfg.user_dn_template ?? "");
    setLdapUsernameAttr(cfg.username_attr);
    setLdapDisplayNameAttr(cfg.display_name_attr);
    setLdapEmailAttr(cfg.email_attr);
    setLdapGroupAttr(cfg.group_attr);
    setLdapGroupBaseDn(cfg.group_base_dn ?? "");
    setLdapGroupFilter(cfg.group_filter);
    setLdapAdminGroups(cfg.admin_groups.join(", "));
    setLdapOperatorGroups(cfg.operator_groups.join(", "));
    setLdapDeveloperGroups(cfg.developer_groups.join(", "));
    setLdapApproverGroups(cfg.approver_groups.join(", "));
    setLdapViewerGroups(cfg.viewer_groups.join(", "));
    setLdapDefaultRole(cfg.default_role);
    setLdapCaCertPem("");
    setLdapClearCaCert(false);
  };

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

  const loadLdap = useCallback(async () => {
    if (!canManageUsers) return;
    try {
      const cfg = await api.getLdapSettings();
      hydrateLdap(cfg);
    } catch {
      // ignore if user lacks permission
    }
  }, [canManageUsers]);

  useEffect(() => {
    void loadAll();
  }, [loadAll]);

  useEffect(() => {
    void loadLdap();
  }, [loadLdap]);

  const handleCreateUser = async (e: FormEvent) => {
    e.preventDefault();
    if (!username.trim()) return;
    if (password && password.length < 8) {
      setError("Password must be at least 8 characters long.");
      return;
    }
    setCreating(true);
    setError(null);
    setNotice(null);
    try {
      const res = await api.createUser({
        username: username.trim(),
        display_name: displayName.trim() || undefined,
        email: email.trim() || undefined,
        role,
        password: password || undefined,
        create_pat: createPat,
        pat_name: "Initial PAT",
      });
      if (res.pat?.plaintext) {
        setMintedPat({ username: res.user.username, plaintext: res.pat.plaintext });
        setCopied(false);
      }
      setNotice(
        password
          ? `Created local user @${res.user.username} with password login enabled.`
          : `Created user @${res.user.username}.`
      );
      setUsername("");
      setDisplayName("");
      setEmail("");
      setPassword("");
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

  const handleSaveUserPassword = async (userId: string, clear = false) => {
    if (!clear && pwEditValue.length < 8) {
      setError("Password must be at least 8 characters long.");
      return;
    }
    setPwEditBusy(true);
    setError(null);
    setNotice(null);
    try {
      const updated = await api.adminSetUserPassword(
        userId,
        clear ? { clear: true } : { password: pwEditValue }
      );
      setPwEditUserId(null);
      setPwEditValue("");
      setNotice(
        clear
          ? `Cleared local password for @${updated.username}.`
          : `Updated password for @${updated.username} (existing sessions revoked).`
      );
      await loadAll();
    } catch (err) {
      setError(err instanceof Error ? err.message : "Failed to update password");
    } finally {
      setPwEditBusy(false);
    }
  };

  const handleDeleteUser = async (u: UserRecord) => {
    if (!window.confirm(`Delete user @${u.username}? Their active jobs will be cancelled and sessions revoked.`)) {
      return;
    }
    const purgeData = window.confirm(
      `Also permanently purge @${u.username}'s virtual home drive, private projects, personal repos, and private jobs from disk?\n\nClick OK to purge all user data, or Cancel to keep files on disk.`
    );
    setError(null);
    setNotice(null);
    try {
      await api.deleteUser(u.id, purgeData);
      setNotice(
        purgeData
          ? `Deleted user @${u.username} and purged their home drive & private data.`
          : `Deleted user @${u.username}.`
      );
      await loadAll();
    } catch (err) {
      setError(err instanceof Error ? err.message : "Failed to delete user");
    }
  };

  const buildLdapRequest = (): UpsertLdapConfigRequest => ({
    enabled: ldapEnabled,
    url: ldapUrl.trim(),
    start_tls: ldapStartTls,
    insecure_skip_verify: ldapSkipVerify,
    ca_cert_pem: ldapCaCertPem.trim() || undefined,
    clear_ca_cert: ldapClearCaCert,
    bind_dn: ldapBindDn.trim() || undefined,
    bind_password: ldapBindPassword || undefined,
    clear_bind_password: ldapClearBindPassword,
    user_base_dn: ldapUserBaseDn.trim(),
    user_filter: ldapUserFilter.trim(),
    user_dn_template: ldapUserDnTemplate.trim() || undefined,
    username_attr: ldapUsernameAttr.trim(),
    display_name_attr: ldapDisplayNameAttr.trim(),
    email_attr: ldapEmailAttr.trim(),
    group_attr: ldapGroupAttr.trim(),
    group_base_dn: ldapGroupBaseDn.trim() || undefined,
    group_filter: ldapGroupFilter.trim(),
    admin_groups: parseGroupCsv(ldapAdminGroups),
    operator_groups: parseGroupCsv(ldapOperatorGroups),
    developer_groups: parseGroupCsv(ldapDeveloperGroups),
    approver_groups: parseGroupCsv(ldapApproverGroups),
    viewer_groups: parseGroupCsv(ldapViewerGroups),
    default_role: ldapDefaultRole,
  });

  const handleSaveLdap = async (e: FormEvent) => {
    e.preventDefault();
    setLdapSaving(true);
    setError(null);
    setNotice(null);
    try {
      const saved = await api.upsertLdapSettings(buildLdapRequest());
      hydrateLdap(saved);
      setNotice(
        saved.enabled
          ? `Saved LDAP configuration (${saved.url}).`
          : "Saved LDAP configuration (currently disabled)."
      );
    } catch (err) {
      setError(err instanceof Error ? err.message : "Failed to save LDAP configuration");
    } finally {
      setLdapSaving(false);
    }
  };

  const handleTestLdap = async () => {
    setLdapTesting(true);
    setLdapTestResult(null);
    setError(null);
    try {
      const res = await api.testLdapSettings({
        config: buildLdapRequest(),
        test_username: ldapTestUsername.trim() || undefined,
      });
      setLdapTestResult(res);
    } catch (err) {
      setError(err instanceof Error ? err.message : "LDAP test request failed");
    } finally {
      setLdapTesting(false);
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
      {notice && (
        <div className="flex items-center gap-2 rounded-lg border border-emerald-800/70 bg-emerald-950/40 px-3 py-2 text-xs text-emerald-200">
          <CheckCircle2 className="h-3.5 w-3.5 shrink-0 text-emerald-400" />
          <span>{notice}</span>
        </div>
      )}

      {/* User Management */}
      <div className="rounded-xl border border-zinc-800 bg-zinc-950/60 p-4 space-y-3">
        <div className="flex items-center justify-between gap-2">
          <div>
            <h3 className="flex items-center gap-1.5 text-sm font-semibold text-zinc-100">
              <Users className="h-4 w-4 text-amber-400" />
              Team Roster & Local Users
            </h3>
            <p className="mt-0.5 text-xs text-zinc-400">
              OIDC and LDAP users are provisioned automatically on first login. Admins can also
              create local database accounts with passwords and/or Personal Access Tokens.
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
          <form
            onSubmit={handleCreateUser}
            className="space-y-2 rounded-lg border border-zinc-800/80 bg-zinc-900/50 p-3"
          >
            <div className="flex items-center gap-1.5 text-xs font-medium text-zinc-300">
              <UserPlus className="h-3.5 w-3.5 text-amber-400" />
              Provision Local User Account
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
                placeholder="Email (optional, for login & git commits)"
                className="rounded-md border border-zinc-800 bg-zinc-950 px-2.5 py-1.5 text-xs text-zinc-100 placeholder-zinc-500 focus:border-amber-500/70 focus:outline-none"
              />
              <input
                type="password"
                value={password}
                onChange={(e) => setPassword(e.target.value)}
                placeholder="Password (min 8 chars, optional)"
                autoComplete="new-password"
                className="rounded-md border border-zinc-800 bg-zinc-950 px-2.5 py-1.5 text-xs text-zinc-100 placeholder-zinc-500 focus:border-amber-500/70 focus:outline-none"
              />
            </div>
            <div className="flex flex-wrap items-center justify-between gap-2 pt-1">
              <div className="flex flex-wrap items-center gap-3">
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
                <label className="flex cursor-pointer items-center gap-2 text-xs text-zinc-400">
                  <input
                    type="checkbox"
                    checked={createPat}
                    onChange={(e) => setCreatePat(e.target.checked)}
                    className="h-3.5 w-3.5 accent-amber-500"
                  />
                  Also mint initial PAT
                </label>
              </div>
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
          {users.map((u) => {
            const source = u.auth_source || (u.oidc_issuer ? "oidc" : u.ldap_dn ? "ldap" : "local");
            const isSelf = me?.user.user_id === u.id;
            const editingPw = pwEditUserId === u.id;

            return (
              <div
                key={u.id}
                className={`rounded-lg border px-3 py-2 ${
                  u.disabled
                    ? "border-zinc-800/50 bg-zinc-950/40 opacity-60"
                    : "border-zinc-800 bg-zinc-900/60"
                }`}
              >
                <div className="flex flex-wrap items-center justify-between gap-2">
                  <div className="min-w-0 flex-1">
                    <div className="flex flex-wrap items-center gap-1.5">
                      <span className="text-xs font-semibold text-zinc-100">{u.display_name}</span>
                      <span className="font-mono text-[11px] text-zinc-400">@{u.username}</span>
                      {source === "oidc" && (
                        <span className="rounded border border-sky-800/60 bg-sky-950/50 px-1.5 py-0.5 text-[10px] text-sky-300">
                          OIDC
                        </span>
                      )}
                      {source === "ldap" && (
                        <span
                          className="rounded border border-violet-800/60 bg-violet-950/50 px-1.5 py-0.5 text-[10px] text-violet-300"
                          title={u.ldap_dn ?? undefined}
                        >
                          LDAP
                        </span>
                      )}
                      {source === "local" && (
                        <span className="rounded border border-zinc-700 bg-zinc-950 px-1.5 py-0.5 text-[10px] text-zinc-400">
                          Local{u.has_password ? " · Password" : ""}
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
                        last login:{" "}
                        {u.last_login_at ? new Date(u.last_login_at).toLocaleString() : "never"}
                      </span>
                    </div>
                  </div>

                  <div className="flex flex-wrap items-center gap-1.5">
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
                        {source === "local" && (
                          <button
                            type="button"
                            onClick={() => {
                              setPwEditUserId(editingPw ? null : u.id);
                              setPwEditValue("");
                            }}
                            className="inline-flex items-center gap-1 rounded-md border border-zinc-800 bg-zinc-950 px-2 py-1 text-[11px] text-zinc-400 hover:border-amber-500/60 hover:text-amber-300"
                            title={u.has_password ? "Reset local password" : "Set local password"}
                          >
                            <KeyRound className="h-3 w-3" />
                            <span>{u.has_password ? "Reset PW" : "Set PW"}</span>
                          </button>
                        )}
                        <button
                          type="button"
                          onClick={() => void handleToggleDisabled(u)}
                          className="rounded-md border border-zinc-800 bg-zinc-950 px-2 py-1 text-[11px] text-zinc-400 hover:border-zinc-700 hover:text-zinc-200"
                        >
                          {u.disabled ? "Enable" : "Disable"}
                        </button>
                        {!isSelf && (
                          <button
                            type="button"
                            onClick={() => void handleDeleteUser(u)}
                            className="rounded-md border border-zinc-800 bg-zinc-950 p-1 text-zinc-500 hover:border-rose-700/70 hover:text-rose-300"
                            title={`Delete @${u.username}`}
                          >
                            <Trash2 className="h-3.5 w-3.5" />
                          </button>
                        )}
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

                {editingPw && canManageUsers && (
                  <div className="mt-2 flex flex-wrap items-center gap-2 border-t border-zinc-800/80 pt-2">
                    <input
                      type="password"
                      value={pwEditValue}
                      onChange={(e) => setPwEditValue(e.target.value)}
                      placeholder="New password (min 8 chars)"
                      autoComplete="new-password"
                      className="min-w-[180px] flex-1 rounded-md border border-zinc-800 bg-zinc-950 px-2.5 py-1 text-xs text-zinc-100 placeholder-zinc-500 focus:border-amber-500/70 focus:outline-none"
                    />
                    <button
                      type="button"
                      disabled={pwEditBusy || pwEditValue.length < 8}
                      onClick={() => void handleSaveUserPassword(u.id, false)}
                      className="rounded-md bg-amber-500 px-2.5 py-1 text-[11px] font-semibold text-zinc-950 hover:bg-amber-400 disabled:opacity-50"
                    >
                      Save Password
                    </button>
                    {u.has_password && (
                      <button
                        type="button"
                        disabled={pwEditBusy}
                        onClick={() => void handleSaveUserPassword(u.id, true)}
                        className="rounded-md border border-rose-800/70 bg-rose-950/40 px-2.5 py-1 text-[11px] text-rose-300 hover:bg-rose-900/50 disabled:opacity-50"
                      >
                        Clear PW
                      </button>
                    )}
                    <button
                      type="button"
                      onClick={() => {
                        setPwEditUserId(null);
                        setPwEditValue("");
                      }}
                      className="text-[11px] text-zinc-400 hover:text-zinc-200"
                    >
                      Cancel
                    </button>
                  </div>
                )}
              </div>
            );
          })}
        </div>
      </div>

      {/* LDAP Directory Authentication (Admin-only) */}
      {canManageUsers && (
        <form
          onSubmit={handleSaveLdap}
          className="rounded-xl border border-zinc-800 bg-zinc-950/60 p-4 space-y-3"
        >
          <div className="flex flex-wrap items-center justify-between gap-2">
            <div>
              <h3 className="flex items-center gap-1.5 text-sm font-semibold text-zinc-100">
                <Network className="h-4 w-4 text-violet-400" />
                LDAP Directory Authentication
                {ldapMeta && (
                  <span
                    className={`rounded border px-1.5 py-0.5 text-[10px] font-medium ${
                      ldapMeta.enabled
                        ? "border-emerald-700/70 bg-emerald-950/50 text-emerald-300"
                        : "border-zinc-700 bg-zinc-900 text-zinc-400"
                    }`}
                  >
                    {ldapMeta.enabled ? `enabled (${ldapMeta.source})` : "disabled"}
                  </span>
                )}
              </h3>
              <p className="mt-0.5 text-xs text-zinc-400">
                Authenticate against Active Directory, OpenLDAP, FreeIPA, or LLDAP over{" "}
                <code className="font-mono">ldaps://</code> or StartTLS with automatic group-to-role
                RBAC mapping.
              </p>
            </div>
            <label className="inline-flex cursor-pointer items-center gap-2 text-xs font-medium text-zinc-200">
              <input
                type="checkbox"
                checked={ldapEnabled}
                onChange={(e) => setLdapEnabled(e.target.checked)}
                className="h-3.5 w-3.5 accent-violet-500"
              />
              Enable LDAP Login
            </label>
          </div>

          <div className="grid grid-cols-1 gap-2 sm:grid-cols-2">
            <label className="space-y-1">
              <span className="text-[11px] text-zinc-400">Server URL</span>
              <input
                type="text"
                value={ldapUrl}
                onChange={(e) => setLdapUrl(e.target.value)}
                placeholder="ldaps://ldap.example.com:636"
                className="w-full rounded-md border border-zinc-800 bg-zinc-900 px-2.5 py-1.5 font-mono text-xs text-zinc-100 placeholder-zinc-600 focus:border-violet-500/70 focus:outline-none"
              />
            </label>
            <label className="space-y-1">
              <span className="text-[11px] text-zinc-400">User Base DN</span>
              <input
                type="text"
                value={ldapUserBaseDn}
                onChange={(e) => setLdapUserBaseDn(e.target.value)}
                placeholder="ou=people,dc=example,dc=com"
                className="w-full rounded-md border border-zinc-800 bg-zinc-900 px-2.5 py-1.5 font-mono text-xs text-zinc-100 placeholder-zinc-600 focus:border-violet-500/70 focus:outline-none"
              />
            </label>
            <label className="space-y-1">
              <span className="text-[11px] text-zinc-400">Service Bind DN (optional)</span>
              <input
                type="text"
                value={ldapBindDn}
                onChange={(e) => setLdapBindDn(e.target.value)}
                placeholder="cn=burl-ro,ou=services,dc=example,dc=com"
                className="w-full rounded-md border border-zinc-800 bg-zinc-900 px-2.5 py-1.5 font-mono text-xs text-zinc-100 placeholder-zinc-600 focus:border-violet-500/70 focus:outline-none"
              />
            </label>
            <label className="space-y-1">
              <span className="flex items-center justify-between text-[11px] text-zinc-400">
                <span>
                  Service Bind Password{" "}
                  {ldapMeta?.has_bind_password && !ldapClearBindPassword ? "(stored)" : ""}
                </span>
                {ldapMeta?.has_bind_password && (
                  <button
                    type="button"
                    onClick={() => setLdapClearBindPassword((v) => !v)}
                    className="text-[10px] text-zinc-400 underline hover:text-rose-300"
                  >
                    {ldapClearBindPassword ? "Keep stored" : "Clear stored"}
                  </button>
                )}
              </span>
              <input
                type="password"
                value={ldapBindPassword}
                onChange={(e) => {
                  setLdapBindPassword(e.target.value);
                  setLdapClearBindPassword(false);
                }}
                placeholder={
                  ldapMeta?.has_bind_password && !ldapClearBindPassword
                    ? "•••••••• (leave blank to keep)"
                    : "Bind password"
                }
                autoComplete="new-password"
                className="w-full rounded-md border border-zinc-800 bg-zinc-900 px-2.5 py-1.5 text-xs text-zinc-100 placeholder-zinc-600 focus:border-violet-500/70 focus:outline-none"
              />
            </label>
          </div>

          <div className="grid grid-cols-1 gap-2 sm:grid-cols-2">
            <label className="space-y-1">
              <span className="text-[11px] text-zinc-400">User Search Filter</span>
              <input
                type="text"
                value={ldapUserFilter}
                onChange={(e) => setLdapUserFilter(e.target.value)}
                className="w-full rounded-md border border-zinc-800 bg-zinc-900 px-2.5 py-1.5 font-mono text-xs text-zinc-100 focus:border-violet-500/70 focus:outline-none"
              />
            </label>
            <label className="space-y-1">
              <span className="text-[11px] text-zinc-400">Default RBAC Role</span>
              <select
                value={ldapDefaultRole}
                onChange={(e) => setLdapDefaultRole(e.target.value as Role)}
                className="w-full rounded-md border border-zinc-800 bg-zinc-900 px-2.5 py-1.5 text-xs text-zinc-100 focus:border-violet-500/70 focus:outline-none"
              >
                {ALL_ROLES.map((r) => (
                  <option key={r} value={r}>
                    {r}
                  </option>
                ))}
              </select>
            </label>
          </div>

          <div className="flex flex-wrap items-center gap-4 text-xs text-zinc-400">
            <label className="inline-flex cursor-pointer items-center gap-1.5">
              <input
                type="checkbox"
                checked={ldapStartTls}
                onChange={(e) => setLdapStartTls(e.target.checked)}
                className="h-3.5 w-3.5 accent-violet-500"
              />
              StartTLS (for <code className="font-mono">ldap://</code>)
            </label>
            <label className="inline-flex cursor-pointer items-center gap-1.5">
              <input
                type="checkbox"
                checked={ldapSkipVerify}
                onChange={(e) => setLdapSkipVerify(e.target.checked)}
                className="h-3.5 w-3.5 accent-amber-500"
              />
              Skip TLS certificate verify (lab only)
            </label>
          </div>

          {/* Collapsible Advanced Attributes, Groups & CA Cert */}
          <button
            type="button"
            onClick={() => setLdapAdvancedOpen((v) => !v)}
            className="inline-flex items-center gap-1 text-xs font-medium text-zinc-400 hover:text-zinc-200"
          >
            {ldapAdvancedOpen ? (
              <ChevronDown className="h-3.5 w-3.5" />
            ) : (
              <ChevronRight className="h-3.5 w-3.5" />
            )}
            Attributes, Group-to-Role Mappings, Direct Bind & Custom CA
          </button>

          {ldapAdvancedOpen && (
            <div className="space-y-2.5 rounded-lg border border-zinc-800/80 bg-zinc-900/40 p-3">
              <div className="grid grid-cols-1 gap-2 sm:grid-cols-2">
                <label className="space-y-1">
                  <span className="text-[11px] text-zinc-400">
                    Direct Bind DN Template (optional)
                  </span>
                  <input
                    type="text"
                    value={ldapUserDnTemplate}
                    onChange={(e) => setLdapUserDnTemplate(e.target.value)}
                    placeholder="uid={username},ou=people,dc=example,dc=com"
                    className="w-full rounded-md border border-zinc-800 bg-zinc-950 px-2.5 py-1.5 font-mono text-xs text-zinc-100 placeholder-zinc-600 focus:border-violet-500/70 focus:outline-none"
                  />
                </label>
                <label className="space-y-1">
                  <span className="text-[11px] text-zinc-400">
                    Secondary Group Base DN (optional, e.g. OpenLDAP)
                  </span>
                  <input
                    type="text"
                    value={ldapGroupBaseDn}
                    onChange={(e) => setLdapGroupBaseDn(e.target.value)}
                    placeholder="ou=groups,dc=example,dc=com"
                    className="w-full rounded-md border border-zinc-800 bg-zinc-950 px-2.5 py-1.5 font-mono text-xs text-zinc-100 placeholder-zinc-600 focus:border-violet-500/70 focus:outline-none"
                  />
                </label>
              </div>

              <div className="grid grid-cols-2 gap-2 sm:grid-cols-4">
                <label className="space-y-1">
                  <span className="text-[11px] text-zinc-400">Username Attr</span>
                  <input
                    type="text"
                    value={ldapUsernameAttr}
                    onChange={(e) => setLdapUsernameAttr(e.target.value)}
                    className="w-full rounded-md border border-zinc-800 bg-zinc-950 px-2 py-1 font-mono text-xs text-zinc-100 focus:border-violet-500/70 focus:outline-none"
                  />
                </label>
                <label className="space-y-1">
                  <span className="text-[11px] text-zinc-400">Display Name Attr</span>
                  <input
                    type="text"
                    value={ldapDisplayNameAttr}
                    onChange={(e) => setLdapDisplayNameAttr(e.target.value)}
                    className="w-full rounded-md border border-zinc-800 bg-zinc-950 px-2 py-1 font-mono text-xs text-zinc-100 focus:border-violet-500/70 focus:outline-none"
                  />
                </label>
                <label className="space-y-1">
                  <span className="text-[11px] text-zinc-400">Email Attr</span>
                  <input
                    type="text"
                    value={ldapEmailAttr}
                    onChange={(e) => setLdapEmailAttr(e.target.value)}
                    className="w-full rounded-md border border-zinc-800 bg-zinc-950 px-2 py-1 font-mono text-xs text-zinc-100 focus:border-violet-500/70 focus:outline-none"
                  />
                </label>
                <label className="space-y-1">
                  <span className="text-[11px] text-zinc-400">Group Attr</span>
                  <input
                    type="text"
                    value={ldapGroupAttr}
                    onChange={(e) => setLdapGroupAttr(e.target.value)}
                    className="w-full rounded-md border border-zinc-800 bg-zinc-950 px-2 py-1 font-mono text-xs text-zinc-100 focus:border-violet-500/70 focus:outline-none"
                  />
                </label>
              </div>

              <label className="block space-y-1">
                <span className="text-[11px] text-zinc-400">Secondary Group Filter</span>
                <input
                  type="text"
                  value={ldapGroupFilter}
                  onChange={(e) => setLdapGroupFilter(e.target.value)}
                  className="w-full rounded-md border border-zinc-800 bg-zinc-950 px-2.5 py-1.5 font-mono text-xs text-zinc-100 focus:border-violet-500/70 focus:outline-none"
                />
              </label>

              <div className="grid grid-cols-1 gap-2 sm:grid-cols-2">
                <label className="space-y-1">
                  <span className="text-[11px] text-zinc-400">Admin Groups (CN or DN, CSV)</span>
                  <input
                    type="text"
                    value={ldapAdminGroups}
                    onChange={(e) => setLdapAdminGroups(e.target.value)}
                    placeholder="burl-admins, cn=admins,ou=groups,dc=example,dc=com"
                    className="w-full rounded-md border border-zinc-800 bg-zinc-950 px-2.5 py-1 text-xs text-zinc-100 placeholder-zinc-600 focus:border-violet-500/70 focus:outline-none"
                  />
                </label>
                <label className="space-y-1">
                  <span className="text-[11px] text-zinc-400">Operator Groups (CSV)</span>
                  <input
                    type="text"
                    value={ldapOperatorGroups}
                    onChange={(e) => setLdapOperatorGroups(e.target.value)}
                    placeholder="burl-operators"
                    className="w-full rounded-md border border-zinc-800 bg-zinc-950 px-2.5 py-1 text-xs text-zinc-100 placeholder-zinc-600 focus:border-violet-500/70 focus:outline-none"
                  />
                </label>
                <label className="space-y-1">
                  <span className="text-[11px] text-zinc-400">Developer Groups (CSV)</span>
                  <input
                    type="text"
                    value={ldapDeveloperGroups}
                    onChange={(e) => setLdapDeveloperGroups(e.target.value)}
                    placeholder="burl-devs, engineering"
                    className="w-full rounded-md border border-zinc-800 bg-zinc-950 px-2.5 py-1 text-xs text-zinc-100 placeholder-zinc-600 focus:border-violet-500/70 focus:outline-none"
                  />
                </label>
                <label className="space-y-1">
                  <span className="text-[11px] text-zinc-400">Approver Groups (CSV)</span>
                  <input
                    type="text"
                    value={ldapApproverGroups}
                    onChange={(e) => setLdapApproverGroups(e.target.value)}
                    placeholder="burl-approvers"
                    className="w-full rounded-md border border-zinc-800 bg-zinc-950 px-2.5 py-1 text-xs text-zinc-100 placeholder-zinc-600 focus:border-violet-500/70 focus:outline-none"
                  />
                </label>
                <label className="space-y-1 sm:col-span-2">
                  <span className="text-[11px] text-zinc-400">Viewer Groups (CSV)</span>
                  <input
                    type="text"
                    value={ldapViewerGroups}
                    onChange={(e) => setLdapViewerGroups(e.target.value)}
                    placeholder="burl-viewers"
                    className="w-full rounded-md border border-zinc-800 bg-zinc-950 px-2.5 py-1 text-xs text-zinc-100 placeholder-zinc-600 focus:border-violet-500/70 focus:outline-none"
                  />
                </label>
              </div>

              <label className="block space-y-1">
                <span className="flex items-center justify-between text-[11px] text-zinc-400">
                  <span>
                    Custom CA Certificate PEM{" "}
                    {ldapMeta?.has_ca_cert && !ldapClearCaCert ? "(stored)" : "(optional)"}
                  </span>
                  {ldapMeta?.has_ca_cert && (
                    <button
                      type="button"
                      onClick={() => setLdapClearCaCert((v) => !v)}
                      className="text-[10px] text-zinc-400 underline hover:text-rose-300"
                    >
                      {ldapClearCaCert ? "Keep stored" : "Clear stored"}
                    </button>
                  )}
                </span>
                <textarea
                  rows={3}
                  value={ldapCaCertPem}
                  onChange={(e) => {
                    setLdapCaCertPem(e.target.value);
                    setLdapClearCaCert(false);
                  }}
                  placeholder={
                    ldapMeta?.has_ca_cert && !ldapClearCaCert
                      ? "Leave blank to keep stored CA PEM"
                      : "-----BEGIN CERTIFICATE-----\n..."
                  }
                  className="w-full rounded-md border border-zinc-800 bg-zinc-950 px-2.5 py-1.5 font-mono text-[11px] text-zinc-100 placeholder-zinc-600 focus:border-violet-500/70 focus:outline-none"
                />
              </label>
            </div>
          )}

          {/* Test & Save Row */}
          <div className="flex flex-wrap items-center justify-between gap-2 pt-1">
            <div className="flex flex-1 flex-wrap items-center gap-2">
              <input
                type="text"
                value={ldapTestUsername}
                onChange={(e) => setLdapTestUsername(e.target.value)}
                placeholder="Optional username to test lookup"
                className="min-w-[180px] flex-1 rounded-md border border-zinc-800 bg-zinc-900 px-2.5 py-1.5 text-xs text-zinc-100 placeholder-zinc-500 focus:border-violet-500/70 focus:outline-none"
              />
              <button
                type="button"
                disabled={ldapTesting || !ldapUrl.trim()}
                onClick={() => void handleTestLdap()}
                className="inline-flex items-center gap-1.5 rounded-md border border-zinc-700 bg-zinc-900 px-3 py-1.5 text-xs font-medium text-zinc-200 hover:border-violet-500/60 hover:text-white disabled:opacity-50"
              >
                {ldapTesting && <Loader2 className="h-3 w-3 animate-spin" />}
                Test LDAP
              </button>
            </div>
            <button
              type="submit"
              disabled={ldapSaving}
              className="inline-flex items-center gap-1.5 rounded-md bg-violet-500 px-3.5 py-1.5 text-xs font-semibold text-white hover:bg-violet-400 disabled:opacity-50"
            >
              {ldapSaving && <Loader2 className="h-3 w-3 animate-spin" />}
              Save LDAP Settings
            </button>
          </div>

          {ldapTestResult && (
            <div
              className={`rounded-lg border px-3 py-2 text-xs space-y-1 ${
                ldapTestResult.ok
                  ? "border-emerald-700/70 bg-emerald-950/35 text-emerald-200"
                  : "border-rose-700/70 bg-rose-950/40 text-rose-200"
              }`}
            >
              <div className="flex items-center justify-between gap-2">
                <span className="inline-flex items-center gap-1.5 font-medium">
                  {ldapTestResult.ok ? (
                    <CheckCircle2 className="h-3.5 w-3.5 text-emerald-400" />
                  ) : (
                    <XCircle className="h-3.5 w-3.5 text-rose-400" />
                  )}
                  {ldapTestResult.message}
                </span>
                <span className="font-mono text-[10px] opacity-75">
                  {ldapTestResult.latency_ms}ms
                </span>
              </div>
              {ldapTestResult.user_dn && (
                <div className="font-mono text-[10.5px] opacity-85 space-y-0.5">
                  <div>DN: {ldapTestResult.user_dn}</div>
                  {ldapTestResult.email && <div>Email: {ldapTestResult.email}</div>}
                  {ldapTestResult.mapped_role && (
                    <div>Mapped Role: {ldapTestResult.mapped_role}</div>
                  )}
                  {ldapTestResult.groups.length > 0 && (
                    <div>Groups: {ldapTestResult.groups.join(", ")}</div>
                  )}
                </div>
              )}
            </div>
          )}
        </form>
      )}

      {/* Control-Plane Security & RBAC Audit Log */}
      <div className="rounded-xl border border-zinc-800 bg-zinc-950/60 p-4 space-y-3">
        <div>
          <h3 className="flex items-center gap-1.5 text-sm font-semibold text-zinc-100">
            <Shield className="h-4 w-4 text-emerald-400" />
            Control-Plane Audit Log
          </h3>
          <p className="mt-0.5 text-xs text-zinc-400">
            Append-only ledger of Local/LDAP/OIDC/token logins, PAT lifecycle, password resets, role
            changes, HITL approvals, cancellations, terminal attaches, and Git pushes.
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
