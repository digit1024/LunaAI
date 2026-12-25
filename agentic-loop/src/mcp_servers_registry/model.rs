#[derive(Debug, Clone, PartialEq)]
pub enum ServerStatus {
    Connected,
    Failed(String), // error message
    /// Present in config with `"disabled": true`; never connected or retried.
    Disabled,
}
pub struct  ServerWithStatus {
    pub server_name: String,
    pub server_status: ServerStatus,
}