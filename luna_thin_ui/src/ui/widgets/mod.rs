//! UI Widgets for ThinUI
//!
//! Reusable components matching the original desktop app styling.

pub mod error_banner;
pub mod info_banner;
pub mod markdown_viewer;
pub mod mcp_auth_card;
pub mod message_bubble;
pub mod selectable_text;
pub mod menu_bar;
pub mod page_header;
pub mod tool_call;
pub mod typing_indicator;
pub mod recalled_memories_popup;
pub mod secondary_text;
pub mod warning_banner;

pub use error_banner::error_banner;
pub use info_banner::info_banner;
pub use message_bubble::{message_bubble, BubbleContext};
pub use tool_call::{ToolCallWidget, ToolCallStatus, ToolCallMessage};
pub use secondary_text::secondary_text;
pub use warning_banner::warning_banner;
pub use typing_indicator::typing_indicator;

