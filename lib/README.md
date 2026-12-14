# hyprland-preview-share-picker-lib

This project contains the code for everything related to communication with the hyprland server.

## Installation

You can add the library to your project using the following line in the `Cargo.toml` file:
```toml
[dependencies]
hyprland-preview-share-picker-lib = { git = "https://github.com/WhySoBad/hyprland-preview-share-picker" }
```

If you want to use monitor transformations it's recommended to enable the `hyprland-rs` feature flag which is disabled by default.

## Usage

Using this library it's very easy to capture frames using the `hyprland-toplevel-export-v1` and `wlr-screencopy-unstable-v1` protocols.

```rust
use wayland_client::Connection;
use hyprland_preview_share_picker_lib::*;

// window handle as returned by `hyprctl clients -j` in the `address` field
const WINDOW_HANDLE: u64 = 0x5713073a6a20;

fn main() {
    let connection = Connection::connect_to_env().unwrap();

    // initialize new frame manager which can be used to capture multiple frames
    let mut frame_manager = FrameManager::new(&connection).unwrap();
    let buffer = frame_manager.capture_frame(WINDOW_HANDLE).unwrap();
    let image = Image::new(buffer).unwrap();
    // do something with the image

    // initialize new output manager which can be used to capture multiple frames
    let mut output_manager = OutputManager::new(&connection).unwrap();
    // take first output and capture it
    let (wl_output, output) = output_manager.outputs.first().unwrap().clone();
    let buffer = output_manager.capture_output(&wl_output).unwrap();
    let image = Image::new(buffer).unwrap();
    // do something with the image
}
```

### Workspace previews

On Hyprland with the native workspace capture protocols, a workspace-aware
desktop portal supplies a list of shareable workspaces. Reuse one
`WorkspaceManager` to capture their previews sequentially:

```rust
use hyprland_preview_share_picker_lib::{
    image::Image, workspace::Workspace, workspace_capture::WorkspaceManager,
};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let list = std::env::var("XDPH_WORKSPACE_SHARING_LIST_V3")?;
    let mut manager = WorkspaceManager::new()?;
    for workspace in Workspace::parse_list_v3(&list) {
        let image = Image::new(manager.capture_frame(&workspace)?)?;
        // Display image; workspace.selection() returns the portal's selection string.
    }
    Ok(())
}
```

The manager resolves workspace names and output membership using native
Wayland handles, captures the full workspace scene, and bounds its event waits.
A missing protocol, disappeared workspace, or failed frame returns an error.
Use `new_until` and `capture_frame_until` with a shared deadline to bound a
batch of captures. Full-scene previews should be captured before showing the
picker to avoid including its own surface.
