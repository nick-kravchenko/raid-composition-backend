//! Discord server integration: the bot reports servers and members over the internal API, admins
//! link a server to a site guild, and member nicknames feed display names.
pub mod bot_client;
pub mod cleanup;
pub mod internal;
pub mod links;

#[cfg(test)]
mod tests;

/// Discord ids are unsigned 64-bit snowflakes, sent as decimal strings.
pub(crate) fn is_snowflake(value: &str) -> bool {
    !value.is_empty() && value.len() <= 20 && value.bytes().all(|byte| byte.is_ascii_digit())
}

#[cfg(test)]
mod snowflake_tests {
    use super::is_snowflake;

    #[test]
    fn accepts_only_decimal_ids() {
        assert!(is_snowflake("123456789012345678"));
        assert!(!is_snowflake(""));
        assert!(!is_snowflake("12a"));
        assert!(!is_snowflake("-1"));
        assert!(!is_snowflake("123456789012345678901"));
    }
}
