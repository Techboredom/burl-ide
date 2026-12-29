use crate::job::{AgentKind, JobVisibility};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use std::fmt;
use std::str::FromStr;
use uuid::Uuid;

/// Built-in Burl RBAC roles (Phase 9B).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Role {
    Viewer,
    Approver,
    Developer,
    Operator,
    Admin,
}

impl Role {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Viewer => "viewer",
            Self::Approver => "approver",
            Self::Developer => "developer",
            Self::Operator => "operator",
            Self::Admin => "admin",
        }
    }

    /// Can manage team-wide settings (model providers, runtimes, policies, notifications, global credentials)
    /// and view control-plane audit logs.
    pub fn can_manage_system(self) -> bool {
        matches!(self, Self::Admin | Self::Operator)
    }

    /// Can manage user accounts and RBAC role assignments.
    pub fn can_manage_users(self) -> bool {
        matches!(self, Self::Admin)
    }

    /// Can launch new coding jobs.
    pub fn can_create_jobs(self) -> bool {
        matches!(self, Self::Admin | Self::Operator | Self::Developer)
    }

    /// Can view a job given its visibility and whether the actor owns it.
    pub fn can_view_job(self, visibility: JobVisibility, is_owner: bool) -> bool {
        if matches!(self, Self::Admin | Self::Operator) {
            return true;
        }
        visibility == JobVisibility::Shared || is_owner
    }

    /// Can mutate a job's workspace, git repo, steering, terminal, or delete the job.
    pub fn can_write_job(self, is_owner: bool) -> bool {
        match self {
            Self::Admin | Self::Operator => true,
            Self::Developer => is_owner,
            Self::Approver | Self::Viewer => false,
        }
    }

    /// Can resolve HITL approval gates or pause/unpause/cancel a job.
    pub fn can_approve_or_halt_job(self, visibility: JobVisibility, is_owner: bool) -> bool {
        match self {
            Self::Admin | Self::Operator => true,
            Self::Approver => visibility == JobVisibility::Shared || is_owner,
            Self::Developer => is_owner,
            Self::Viewer => false,
        }
    }
}

impl fmt::Display for Role {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for Role {
    type Err = String;

    fn from_str(s: &str) -> std::result::Result<Self, Self::Err> {
        match s.trim().to_ascii_lowercase().as_str() {
            "viewer" => Ok(Self::Viewer),
            "approver" => Ok(Self::Approver),
            "developer" => Ok(Self::Developer),
            "operator" => Ok(Self::Operator),
            "admin" => Ok(Self::Admin),
            other => Err(format!("unknown role '{other}'")),
        }
    }
}

/// How the current request was authenticated.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AuthMethod {
    Loopback,
    StaticToken,
    TrustedProxy,
    SessionCookie,
    ApiToken,
}

fn default_auth_source() -> String {
    "local".to_string()
}

/// Persisted user account in `burl-store`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct User {
    pub id: Uuid,
    pub username: String,
    pub display_name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub email: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub avatar_url: Option<String>,
    pub role: Role,
    /// Identity source: `"local"`, `"ldap"`, or `"oidc"`.
    #[serde(default = "default_auth_source")]
    pub auth_source: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub oidc_subject: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub oidc_issuer: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ldap_dn: Option<String>,
    /// Indicates whether a local password hash is set (hash itself is never exposed on `User`).
    #[serde(default)]
    pub has_password: bool,
    pub disabled: bool,
    pub created_at: DateTime<Utc>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_login_at: Option<DateTime<Utc>>,
}

/// Resolved identity attached to every authenticated HTTP request & WebSocket upgrade.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ActorContext {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub user_id: Option<Uuid>,
    pub username: String,
    pub display_name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub email: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub avatar_url: Option<String>,
    pub role: Role,
    pub auth_method: AuthMethod,
    /// Optional PAT scopes restricting an `AuthMethod::ApiToken` actor.
    /// `None` means full role permissions (sessions, loopback, static token, trusted proxy).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scopes: Option<Vec<String>>,
}

impl ActorContext {
    pub fn from_user(user: &User, auth_method: AuthMethod) -> Self {
        Self {
            user_id: Some(user.id),
            username: user.username.clone(),
            display_name: user.display_name.clone(),
            email: user.email.clone(),
            avatar_url: user.avatar_url.clone(),
            role: user.role,
            auth_method,
            scopes: None,
        }
    }

    pub fn from_user_with_scopes(
        user: &User,
        auth_method: AuthMethod,
        scopes: Vec<String>,
    ) -> Self {
        Self {
            user_id: Some(user.id),
            username: user.username.clone(),
            display_name: user.display_name.clone(),
            email: user.email.clone(),
            avatar_url: user.avatar_url.clone(),
            role: user.role,
            auth_method,
            scopes: Some(scopes),
        }
    }

    pub fn synthetic_admin(auth_method: AuthMethod) -> Self {
        Self {
            user_id: None,
            username: "local".to_string(),
            display_name: "Local Admin".to_string(),
            email: None,
            avatar_url: None,
            role: Role::Admin,
            auth_method,
            scopes: None,
        }
    }

    /// Returns whether this actor has the required PAT scope (always `true` when not
    /// restricted by PAT scopes, or when scopes contain `*` / `all` / `admin` or an
    /// exact or resource-wildcard match like `jobs:*`).
    pub fn has_scope(&self, required: &str) -> bool {
        let Some(scopes) = self.scopes.as_ref() else {
            return true;
        };
        if scopes.is_empty() {
            return false;
        }
        let req = required.trim().to_ascii_lowercase();
        let req_prefix = req.split(':').next().unwrap_or("");
        scopes.iter().any(|raw| {
            let s = raw.trim().to_ascii_lowercase();
            if s == "*" || s == "all" || s == "full" || s == req {
                return true;
            }
            if let Some(prefix) = s.strip_suffix(":*") {
                if prefix == req_prefix {
                    return true;
                }
            }
            // Write scope on a domain implies read scope on the same domain (e.g. `jobs:write` implies `jobs:read`).
            if let Some(domain) = req.strip_suffix(":read") {
                if s == format!("{domain}:write") {
                    return true;
                }
            }
            // `admin` scope implies all scopes.
            s == "admin"
        })
    }

    /// Returns whether this actor owns a resource attributed to `created_by`.
    /// Unowned / system-created resources (`created_by == None`, e.g., static-token,
    /// loopback, or Forge webhook jobs) are ONLY owned by Operator/Admin roles —
    /// never by arbitrary `Developer` accounts.
    pub fn owns_job(&self, created_by: Option<Uuid>) -> bool {
        match (self.user_id, created_by) {
            (Some(uid), Some(owner)) => uid == owner,
            (_, None) | (None, Some(_)) => self.role.can_manage_system(),
        }
    }
}

/// Persisted browser session record.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SessionRecord {
    pub id: Uuid,
    pub user_id: Uuid,
    pub token_hash: String,
    pub created_at: DateTime<Utc>,
    pub expires_at: DateTime<Utc>,
    pub last_seen_at: DateTime<Utc>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub user_agent: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ip_address: Option<String>,
}

/// Public metadata for a Personal Access Token (plaintext secret is never persisted).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ApiTokenPublic {
    pub id: Uuid,
    pub user_id: Uuid,
    pub name: String,
    pub token_prefix: String,
    pub scopes: Vec<String>,
    pub created_at: DateTime<Utc>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub expires_at: Option<DateTime<Utc>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_used_at: Option<DateTime<Utc>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub revoked_at: Option<DateTime<Utc>>,
}

/// Append-only control-plane security & RBAC audit log record (`audit_events`).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ControlPlaneAuditEvent {
    pub id: Uuid,
    pub ts: DateTime<Utc>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub actor_id: Option<Uuid>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub actor_name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub actor_role: Option<Role>,
    pub action: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub target_type: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub target_id: Option<String>,
    pub summary: String,
    #[serde(default)]
    pub metadata: serde_json::Value,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ip_address: Option<String>,
}

#[derive(Debug, Clone)]
pub struct NewControlPlaneAuditEvent {
    pub actor_id: Option<Uuid>,
    pub actor_name: Option<String>,
    pub actor_role: Option<Role>,
    pub action: String,
    pub target_type: Option<String>,
    pub target_id: Option<String>,
    pub summary: String,
    pub metadata: serde_json::Value,
    pub ip_address: Option<String>,
}

/// Server-persisted per-user saved job template (Phase 9A).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UserJobTemplate {
    pub id: String,
    pub user_id: Uuid,
    pub name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    pub agent: AgentKind,
    pub prompt: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    #[serde(default)]
    pub require_approval: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_turns: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_cost_usd: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thinking_token_budget: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub orchestrator_model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub orchestrator_thinking_token_budget: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub system_prompt: Option<String>,
    #[serde(default)]
    pub system_prompt_replace: bool,
    #[serde(default)]
    pub auto_spawn_jobs: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub auto_spawn_max_depth: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub auto_spawn_max_children: Option<u32>,
    #[serde(default)]
    pub visibility: JobVisibility,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

/// Live presence participant connected to a job stream or terminal.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PresenceParticipant {
    pub connection_id: String,
    pub user_id: String,
    pub display_name: String,
    pub role: Role,
    pub surface: String, // "stream" | "terminal"
    pub connected_at: DateTime<Utc>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rbac_role_permissions_enforce_least_privilege() {
        assert!(Role::Viewer.can_view_job(JobVisibility::Shared, false));
        assert!(!Role::Viewer.can_view_job(JobVisibility::Private, false));
        assert!(!Role::Viewer.can_write_job(true));
        assert!(!Role::Viewer.can_approve_or_halt_job(JobVisibility::Shared, false));
        assert!(!Role::Viewer.can_create_jobs());

        assert!(Role::Approver.can_approve_or_halt_job(JobVisibility::Shared, false));
        assert!(!Role::Approver.can_approve_or_halt_job(JobVisibility::Private, false));
        assert!(!Role::Approver.can_write_job(true));
        assert!(!Role::Approver.can_create_jobs());

        assert!(Role::Developer.can_create_jobs());
        assert!(Role::Developer.can_write_job(true));
        assert!(!Role::Developer.can_write_job(false));
        assert!(Role::Developer.can_view_job(JobVisibility::Private, true));
        assert!(!Role::Developer.can_view_job(JobVisibility::Private, false));
        assert!(!Role::Developer.can_manage_system());

        assert!(Role::Operator.can_manage_system());
        assert!(!Role::Operator.can_manage_users());
        assert!(Role::Operator.can_view_job(JobVisibility::Private, false));
        assert!(Role::Operator.can_write_job(false));

        assert!(Role::Admin.can_manage_system());
        assert!(Role::Admin.can_manage_users());
    }

    #[test]
    fn owns_job_and_pat_scopes_enforce_boundaries() {
        let dev_id = Uuid::new_v4();
        let other_id = Uuid::new_v4();
        let dev = User {
            id: dev_id,
            username: "dev".into(),
            display_name: "Dev".into(),
            email: None,
            avatar_url: None,
            role: Role::Developer,
            auth_source: "local".into(),
            oidc_subject: None,
            oidc_issuer: None,
            ldap_dn: None,
            has_password: false,
            disabled: false,
            created_at: Utc::now(),
            last_login_at: None,
        };
        let actor = ActorContext::from_user_with_scopes(
            &dev,
            AuthMethod::ApiToken,
            vec!["jobs:read".to_string()],
        );
        // Developer owns own jobs, NEVER unowned/system jobs or other users' jobs.
        assert!(actor.owns_job(Some(dev_id)));
        assert!(!actor.owns_job(Some(other_id)));
        assert!(!actor.owns_job(None));

        // Scopes enforced
        assert!(actor.has_scope("jobs:read"));
        assert!(!actor.has_scope("jobs:write"));
        assert!(!actor.has_scope("terminal"));
        assert!(!actor.has_scope("admin"));

        // Operator/Admin still own unowned/system jobs
        let admin = ActorContext::synthetic_admin(AuthMethod::Loopback);
        assert!(admin.owns_job(None));
        assert!(admin.has_scope("admin"));
    }
}
