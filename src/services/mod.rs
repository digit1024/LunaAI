//! Service modules for business logic
//!
//! Services are stateless (or use Arc for shared state) and provide
//! reusable business logic that can be used by both desktop UI and server.

pub mod message_converter;
pub mod conversation_tail;
pub mod context_service;
pub mod context_refs;
pub mod schedule_service;
pub mod memory_rag;
pub mod attachment_rag;
pub mod attachment_repair;
pub mod deep_sleep_service;
pub mod time_awareness;
pub mod voice_mode;
pub mod client_tools;
pub mod vision;

pub use message_converter::MessageConverter;
pub use context_service::ContextService;
pub use schedule_service::{RunOutcome, ScheduleService, ScheduleTaskRequest, TaskError, TaskInput};

