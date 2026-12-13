//! The text of the automatic follow-up messages (see `auto_continue`).
//!
//! Kept apart from `auto_continue`, which needs the native runtime, because
//! the context projection shared with the browser build recognizes these
//! messages too (a reply cut off as a loop never has its reasoning replayed).

/// Every automatic continuation message starts with this, so transcripts,
/// the session database and the WFE show it is not from the user.
pub const MESSAGE_PREFIX: &str = "[lethetic auto-continue]";

/// The synthetic user message for continuation `count` of `max`.
pub fn message(count: u32, max: u32) -> String {
    format!(
        "{MESSAGE_PREFIX} ({count}/{max}) You stopped without calling a tool. Continue with the next step now by calling the appropriate tool. If you are finished, give the final answer in the required format."
    )
}

/// The synthetic user message after the loop detector cut a reply off.
pub fn loop_cut_message(count: u32, max: u32) -> String {
    format!(
        "{MESSAGE_PREFIX} ({count}/{max}) Your last reply was cut off because it was repeating itself. Do not go over the plan again. Continue with the single next step now by calling the appropriate tool."
    )
}

pub fn is_loop_cut_message(message: &str) -> bool {
    message.starts_with(MESSAGE_PREFIX)
        && message.contains("cut off because it was repeating itself")
}
