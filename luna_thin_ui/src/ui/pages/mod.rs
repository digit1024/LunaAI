//! UI Pages for ThinUI
//!
//! Main views: Chat, History, MCP Servers, Settings

pub mod chat;
pub mod history;
pub mod memories;
pub mod mcp_add_dialog;
pub mod mcp_paste_dialog;
pub mod mcp_servers;
pub mod scheduled_tasks;
pub mod settings;

pub use chat::{chat_page, ChatPageState};
pub use history::history_page;
pub use memories::memories_page;
pub use mcp_servers::mcp_servers_page;
pub use scheduled_tasks::scheduled_tasks_page;
pub use settings::settings_page;













