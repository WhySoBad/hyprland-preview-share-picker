use wayland_client;
use wayland_protocols::ext::image_capture_source::v1::client::ext_image_capture_source_v1;
use wayland_protocols::ext::workspace::v1::client::ext_workspace_handle_v1;

pub mod __interfaces {
    use wayland_protocols::ext::image_capture_source::v1::client::__interfaces::*;
    use wayland_protocols::ext::workspace::v1::client::__interfaces::*;
    wayland_scanner::generate_interfaces!("./hyprland-protocols/protocols/hyprland-workspace-image-capture-source-v1.xml");
}

use self::__interfaces::*;
wayland_scanner::generate_client_code!("./hyprland-protocols/protocols/hyprland-workspace-image-capture-source-v1.xml");
