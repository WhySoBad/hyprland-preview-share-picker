use std::time::{Duration, Instant};

use glib::variant::ToVariant;
use gtk4::gdk_pixbuf::Pixbuf;
use gtk4::prelude::{BoxExt, EventControllerExt, FlowBoxChildExt, WidgetExt};
use gtk4::{Box, FlowBox, FlowBoxChild, GestureClick, Label, Picture, ScrolledWindow};
use hyprland_preview_share_picker_lib::image::Image;
use hyprland_preview_share_picker_lib::workspace::Workspace;
use hyprland_preview_share_picker_lib::workspace_capture::WorkspaceManager;

use super::View;
use crate::config::Config;
use crate::image::ImageExt;

pub struct WorkspacesView<'a> {
    workspaces: &'a [Workspace],
    config: &'a Config,
    previews: Vec<Option<Pixbuf>>,
}

impl<'a> WorkspacesView<'a> {
    pub fn new(workspaces: &'a [Workspace], config: &'a Config) -> Self {
        let previews = capture_previews(workspaces, config.image.resize_size);
        Self { workspaces, config, previews }
    }
}

impl View for WorkspacesView<'_> {
    fn build(&self) -> ScrolledWindow {
        let container = FlowBox::builder()
            .vexpand(false)
            .orientation(gtk4::Orientation::Horizontal)
            .row_spacing(self.config.windows.spacing)
            .column_spacing(self.config.windows.spacing)
            .homogeneous(true)
            .min_children_per_line(self.config.windows.min_per_row)
            .max_children_per_line(self.config.windows.max_per_row.min(self.workspaces.len().max(1) as u32))
            .build();
        let show_outputs = has_multiple_outputs(self.workspaces);
        for (workspace, preview) in self.workspaces.iter().zip(&self.previews) {
            let card = WorkspaceCard::new(workspace, self.config, preview.as_ref(), show_outputs);
            container.insert(&card.build(), -1);
        }
        ScrolledWindow::builder().child(&container).css_classes([self.config.classes.notebook_page.as_str()]).build()
    }

    fn label(&self) -> Label {
        Label::builder().css_classes([self.config.classes.tab_label.as_str()]).label("Workspaces").build()
    }
}

struct WorkspaceCard<'a> {
    workspace: &'a Workspace,
    config: &'a Config,
    preview: Option<&'a Pixbuf>,
    show_outputs: bool,
}

impl<'a> WorkspaceCard<'a> {
    fn new(workspace: &'a Workspace, config: &'a Config, preview: Option<&'a Pixbuf>, show_outputs: bool) -> Self {
        Self { workspace, config, preview, show_outputs }
    }

    fn build(&self) -> FlowBoxChild {
        let card = self.build_card();
        self.build_card_container(&card)
    }

    fn build_picture(&self, preview: &Pixbuf) -> Picture {
        let picture = Picture::builder()
            .vexpand(true)
            .valign(gtk4::Align::Center)
            .height_request(self.config.image.widget_size)
            .content_fit(gtk4::ContentFit::Contain)
            .css_classes([self.config.classes.image.as_str()])
            .build();
        picture.set_pixbuf(Some(preview));
        picture
    }

    fn build_card(&self) -> Box {
        let card = Box::builder()
            .orientation(gtk4::Orientation::Vertical)
            .vexpand(false)
            .hexpand(false)
            .halign(gtk4::Align::Fill)
            .valign(gtk4::Align::Start)
            .css_classes([self.config.classes.image_card.as_str()])
            .build();
        let (label_markup, tooltip) = workspace_label(self.workspace, self.show_outputs);
        let label = Label::builder()
            .use_markup(true)
            .label(&label_markup)
            .max_width_chars(1)
            .ellipsize(gtk4::pango::EllipsizeMode::End)
            .single_line_mode(true)
            .tooltip_text(&tooltip)
            .css_classes([self.config.classes.image_label.as_str()])
            .hexpand(false)
            .build();

        if let Some(preview) = self.preview {
            card.append(&self.build_picture(preview));
        } else {
            card.append(
                &Label::builder().height_request(self.config.image.widget_size).label("Preview unavailable").build(),
            );
        }
        card.append(&label);
        card
    }

    fn build_card_container(&self, card: &Box) -> FlowBoxChild {
        let container = FlowBoxChild::builder().halign(gtk4::Align::Fill).valign(gtk4::Align::Fill).child(card).build();
        let selection = self.workspace.selection();
        let clicks = self.config.windows.clicks;
        let gesture = GestureClick::new();
        let click_selection = selection.clone();
        gesture.connect_released(move |gesture, n, _, _| {
            if n as i64 == clicks as i64
                && let Some(widget) = gesture.widget()
            {
                widget
                    .activate_action("win.select", Some(&click_selection.to_variant()))
                    .expect("select action should be registered on the window");
            }
        });
        container.add_controller(gesture);
        container.connect_activate(move |child| {
            child
                .activate_action("win.select", Some(&selection.to_variant()))
                .expect("select action should be registered on the window");
        });
        container
    }
}

/// Output names are only useful when the portal advertises more than one distinct output.
fn has_multiple_outputs(workspaces: &[Workspace]) -> bool {
    let mut outputs = workspaces.iter().flat_map(|workspace| &workspace.outputs);
    outputs.next().is_some_and(|first| outputs.any(|output| output != first))
}

fn workspace_label(workspace: &Workspace, show_outputs: bool) -> (String, String) {
    let title = format!("Workspace {}", workspace.name);
    let escaped_title = glib::markup_escape_text(&title);
    if show_outputs && !workspace.outputs.is_empty() {
        let outputs = workspace.outputs.join(", ");
        let escaped_outputs = glib::markup_escape_text(&outputs);
        (format!(r#"{escaped_title} <span alpha="55%">· {escaped_outputs}</span>"#), format!("{title} · {outputs}"))
    } else {
        (escaped_title.to_string(), title)
    }
}

// Capture the full workspace scene before the layer-shell picker is mapped.
// Use a single deadline for the batch so slow previews cannot hold up the UI.
const PREVIEW_TIMEOUT: Duration = Duration::from_secs(2);

fn capture_previews(workspaces: &[Workspace], size: u32) -> Vec<Option<Pixbuf>> {
    let started = Instant::now();
    let deadline = started + PREVIEW_TIMEOUT;
    let mut previews = Vec::with_capacity(workspaces.len());
    let mut manager = match WorkspaceManager::new_until(deadline) {
        Ok(manager) => manager,
        Err(err) => {
            log::debug!("workspace preview manager unavailable: {err}");
            return (0..workspaces.len()).map(|_| None).collect();
        }
    };
    for workspace in workspaces {
        if Instant::now() >= deadline {
            break;
        }
        let result = manager.capture_frame_until(workspace, deadline).map_err(|err| err.to_string()).and_then(|buffer| {
            let mut image = Image::new(buffer).map_err(|err| err.to_string())?;
            image.resize_to_fit(size);
            image.into_pixbuf().map_err(|err| err.to_string())
        });
        match result {
            Ok(preview) => previews.push(Some(preview)),
            Err(err) => {
                log::debug!("workspace {} preview unavailable: {err}", workspace.id);
                previews.push(None);
            }
        }
    }
    previews.resize_with(workspaces.len(), || None);
    log::debug!(
        "captured {} of {} workspace previews in {:?}",
        previews.iter().flatten().count(),
        workspaces.len(),
        started.elapsed()
    );
    previews
}

#[cfg(test)]
mod tests {
    use super::*;

    fn workspace(name: &str, outputs: &[&str]) -> Workspace {
        Workspace { id: 1, name: name.into(), outputs: outputs.iter().map(|name| (*name).into()).collect() }
    }

    #[test]
    fn checks_distinct_outputs_across_workspaces() {
        assert!(!has_multiple_outputs(&[]));
        assert!(!has_multiple_outputs(&[workspace("1", &[]), workspace("2", &["DP-1"]), workspace("3", &["DP-1"])]));
        assert!(has_multiple_outputs(&[workspace("1", &["DP-1"]), workspace("2", &["HDMI-A-1"])]));
        assert!(has_multiple_outputs(&[workspace("1", &["DP-1", "HDMI-A-1"])]));
    }

    #[test]
    fn labels_are_inline_escaped_and_optional() {
        let workspace = workspace("<Dev>", &["DP&1"]);
        let (label, tooltip) = workspace_label(&workspace, true);
        let (_, text, _) = gtk4::pango::parse_markup(&label, '\0').unwrap();
        assert_eq!(text, "Workspace <Dev> · DP&1");
        assert_eq!(tooltip, text);
        let (label, tooltip) = workspace_label(&workspace, false);
        let (_, text, _) = gtk4::pango::parse_markup(&label, '\0').unwrap();
        assert_eq!(text, "Workspace <Dev>");
        assert_eq!(tooltip, text);
    }
}
