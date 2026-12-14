pub mod buffer;
pub mod error;
pub mod frame;
pub mod image;
pub mod output;
mod protocols;
pub mod toplevel;
pub mod workspace;
pub mod workspace_capture;

#[derive(Default)]
struct Frame {
    pub ready: bool,
    pub requested: bool,
    pub buffer: Option<buffer::Buffer>,
    pub error: Option<error::Error>,
}
