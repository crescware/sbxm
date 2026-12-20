//! Docker Sandboxes自身が返した認証エラーの解釈。

mod is_login_missing;
mod login_service_failure;
mod parse_wake_time;

pub use is_login_missing::is_login_missing;
pub use login_service_failure::LoginServiceFailure;
pub use parse_wake_time::parse_wake_time;

#[cfg(test)]
#[path = "login_test.rs"]
mod login_test;
