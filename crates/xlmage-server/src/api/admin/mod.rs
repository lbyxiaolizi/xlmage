//! Admin-only governance API (`/api/v1/admin/*`).
//!
//! Every endpoint enforces `UserRole::Admin` (and `Permission::Admin` when called with an API token)
//! plus `X-CSRF-Token` on session-authenticated mutations.

pub mod groups;
pub mod ops;
pub mod strategies;
pub mod users;

pub use groups::{
    create_group, delete_group, list_groups, set_group_strategies, update_group,
};
pub use ops::{
    ListAuditLogsQuery, ListJobsQuery, get_settings, list_audit_logs, list_jobs, retry_job,
    update_settings,
};
pub use strategies::{
    TestStrategyConfigRequest, create_strategy, delete_strategy, list_strategies,
    test_existing_strategy, test_strategy_config, update_strategy,
};
pub use users::{
    AdminCreateUserRequest, AdminResetPasswordRequest, create_user, list_users,
    reset_user_password, update_user,
};

pub(super) const MAX_PAGE_SIZE: u32 = 100;

pub(super) const fn default_page() -> u32 {
    1
}

pub(super) const fn default_page_size() -> u32 {
    24
}
