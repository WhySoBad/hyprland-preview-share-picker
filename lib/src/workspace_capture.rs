//! Single-frame workspace previews using the native image-copy-capture protocols.
use std::io::ErrorKind;
use std::os::fd::AsFd;
use std::time::{Duration, Instant};

use rustix::event::{PollFd, PollFlags, Timespec, poll};
use wayland_backend::client::WaylandError;
use wayland_client::protocol::{wl_buffer::WlBuffer, wl_callback, wl_output, wl_registry, wl_shm, wl_shm_pool::WlShmPool};
use wayland_client::{Connection, Dispatch, DispatchError, EventQueue, QueueHandle, delegate_noop, event_created_child};
use wayland_protocols::ext::image_capture_source::v1::client::ext_image_capture_source_v1::ExtImageCaptureSourceV1;
use wayland_protocols::ext::image_copy_capture::v1::client::{
    ext_image_copy_capture_frame_v1::{self, ExtImageCopyCaptureFrameV1},
    ext_image_copy_capture_manager_v1::{self, ExtImageCopyCaptureManagerV1},
    ext_image_copy_capture_session_v1::{self, ExtImageCopyCaptureSessionV1},
};
use wayland_protocols::ext::workspace::v1::client::{
    ext_workspace_group_handle_v1::{self, ExtWorkspaceGroupHandleV1},
    ext_workspace_handle_v1::{self, ExtWorkspaceHandleV1},
    ext_workspace_manager_v1::{self, ExtWorkspaceManagerV1},
};

use crate::buffer::Buffer;
use crate::error::Error;
use crate::protocols::hyprland_workspace_image_capture_source_v1::hyprland_workspace_image_capture_source_manager_v1::{
    CaptureMode, HyprlandWorkspaceImageCaptureSourceManagerV1,
};
use crate::workspace::Workspace;

const CAPTURE_TIMEOUT: Duration = Duration::from_secs(2);

struct WorkspaceGroup {
    handle: ExtWorkspaceGroupHandleV1,
    outputs: Vec<wl_output::WlOutput>,
    workspaces: Vec<ExtWorkspaceHandleV1>,
}

#[derive(Default)]
struct CaptureState {
    generation: u64,
    size: Option<(u32, u32)>,
    format: Option<wl_shm::Format>,
    constrained: bool,
    ready: bool,
    failed: bool,
}

impl CaptureState {
    fn begin_constraints(&mut self) {
        if self.constrained {
            self.size = None;
            self.format = None;
            self.constrained = false;
        }
    }

    fn reset(&mut self) -> u64 {
        // Late events from a cancelled frame/session must not affect its successor.
        *self = Self { generation: self.generation.wrapping_add(1), ..Self::default() };
        self.generation
    }
}

#[derive(Default)]
struct State {
    workspace_global: Option<(wl_registry::WlRegistry, u32)>,
    source_manager: Option<HyprlandWorkspaceImageCaptureSourceManagerV1>,
    copy_manager: Option<ExtImageCopyCaptureManagerV1>,
    shm: Option<wl_shm::WlShm>,
    workspaces: Vec<(ExtWorkspaceHandleV1, String)>,
    groups: Vec<WorkspaceGroup>,
    outputs: Vec<(wl_output::WlOutput, String)>,
    listed: bool,
    finished: bool,
    sync_id: u64,
    synced: u64,
    capture: CaptureState,
}

/// Reusable manager for workspace previews. Its dedicated Wayland connection
/// and event queue isolate capture dispatch from the window and output managers.
pub struct WorkspaceManager {
    connection: Connection,
    queue: EventQueue<State>,
    state: State,
}

impl WorkspaceManager {
    pub fn new() -> Result<Self, Error> {
        Self::new_until(Instant::now() + CAPTURE_TIMEOUT)
    }

    /// Initialize the manager within a caller-provided deadline.
    pub fn new_until(deadline: Instant) -> Result<Self, Error> {
        let connection = Connection::connect_to_env().map_err(Error::WaylandConnect)?;
        let queue = connection.new_event_queue();
        connection.display().get_registry(&queue.handle(), ());
        let mut manager = Self { connection, queue, state: State::default() };
        manager.sync(deadline)?;

        let (registry, name) =
            manager.state.workspace_global.take().ok_or(Error::ProtocolNotAvailable("ext_workspace_manager_v1"))?;
        if manager.state.source_manager.is_none() {
            return Err(Error::ProtocolNotAvailable("hyprland_workspace_image_capture_source_manager_v1"));
        }
        if manager.state.copy_manager.is_none() {
            return Err(Error::ProtocolNotAvailable("ext_image_copy_capture_manager_v1"));
        }
        if manager.state.shm.is_none() {
            return Err(Error::NoShm);
        }
        // Bind the outputs before the workspace manager to obtain group membership.
        let _: ExtWorkspaceManagerV1 = registry.bind(name, 1, &manager.queue.handle(), ());
        manager.wait(deadline, |state| state.listed || state.finished)?;
        if manager.state.finished {
            return Err(Error::WorkspaceUnavailable);
        }
        Ok(manager)
    }

    /// Capture the complete workspace, including output-global desktop layers.
    pub fn capture_frame(&mut self, workspace: &Workspace) -> Result<Buffer, Error> {
        self.capture_frame_until(workspace, Instant::now() + CAPTURE_TIMEOUT)
    }

    /// Capture a full workspace frame within a caller-provided deadline.
    pub fn capture_frame_until(&mut self, workspace: &Workspace, deadline: Instant) -> Result<Buffer, Error> {
        self.sync(deadline)?;
        if self.state.finished {
            return Err(Error::WorkspaceUnavailable);
        }
        let workspace_handle = self.state.workspace_handle(workspace).ok_or(Error::WorkspaceUnavailable)?;
        let generation = self.state.capture.reset();
        let handle = self.queue.handle();
        let source = self.state.source_manager.as_ref().ok_or(Error::Failed)?.create_source(
            &workspace_handle,
            CaptureMode::Everything,
            &handle,
            (),
        );
        let session = self.state.copy_manager.as_ref().ok_or(Error::Failed)?.create_session(
            &source,
            ext_image_copy_capture_manager_v1::Options::empty(),
            &handle,
            generation,
        );

        let result = self.capture_session(&session, generation, deadline);
        session.destroy();
        source.destroy();
        // Queue destruction even on a timeout; the next sync flushes anything
        // still pending and late responses are ignored by their generation.
        if let Err(err) = self.queue.flush()
            && !would_block(&err)
        {
            log::debug!("unable to flush workspace capture cleanup: {err}");
        }
        result
    }

    fn capture_session(
        &mut self,
        session: &ExtImageCopyCaptureSessionV1,
        generation: u64,
        deadline: Instant,
    ) -> Result<Buffer, Error> {
        self.wait(deadline, |state| state.capture.constrained || state.capture.failed)?;
        let capture = &self.state.capture;
        if capture.failed {
            return Err(Error::Failed);
        }
        let (width, height) = capture.size.ok_or(Error::Failed)?;
        let format = capture.format.ok_or(Error::Failed)?;
        let stride = width.checked_mul(4).ok_or(Error::Failed)?;
        let shm = self.state.shm.as_ref().ok_or(Error::NoShm)?;
        let handle = self.queue.handle();
        let buffer = Buffer::new(shm, width, height, stride, format, &handle, ())?;
        let frame = session.create_frame(&handle, generation);
        frame.attach_buffer(&buffer.buffer);
        frame.damage_buffer(0, 0, width as i32, height as i32);
        frame.capture();
        let result = self.wait(deadline, |state| state.capture.ready || state.capture.failed);
        frame.destroy();
        if let Err(err) = result {
            buffer.destroy();
            return Err(err);
        }
        if self.state.capture.failed {
            buffer.destroy();
            return Err(Error::Failed);
        }
        Ok(buffer)
    }

    fn sync(&mut self, deadline: Instant) -> Result<(), Error> {
        self.state.sync_id = self.state.sync_id.wrapping_add(1);
        let id = self.state.sync_id;
        self.connection.display().sync(&self.queue.handle(), id);
        self.wait(deadline, |state| state.synced == id)
    }

    fn wait(&mut self, deadline: Instant, done: impl Fn(&State) -> bool) -> Result<(), Error> {
        loop {
            self.queue.dispatch_pending(&mut self.state).map_err(Error::WaylandDispatch)?;
            if done(&self.state) {
                return Ok(());
            }
            if Instant::now() >= deadline {
                return Err(Error::CaptureTimeout);
            }

            let Some(guard) = self.queue.prepare_read() else { continue };
            let events = match self.queue.flush() {
                Ok(()) => PollFlags::IN,
                Err(err) if would_block(&err) => PollFlags::IN | PollFlags::OUT,
                Err(err) => return Err(dispatch_error(err)),
            };
            let ready = wait_for_socket(guard.connection_fd(), events, deadline)?;
            if ready.intersects(PollFlags::IN | PollFlags::ERR | PollFlags::HUP | PollFlags::NVAL)
                && let Err(err) = guard.read()
                && !would_block(&err)
            {
                return Err(dispatch_error(err));
            }
            // A write-only wakeup drops the read guard and retries the flush.
        }
    }
}

fn dispatch_error(err: WaylandError) -> Error {
    Error::WaylandDispatch(DispatchError::Backend(err))
}

fn would_block(err: &WaylandError) -> bool {
    matches!(err, WaylandError::Io(err) if err.kind() == ErrorKind::WouldBlock)
}

fn wait_for_socket(fd: impl AsFd, events: PollFlags, deadline: Instant) -> Result<PollFlags, Error> {
    loop {
        let remaining = deadline.checked_duration_since(Instant::now()).ok_or(Error::CaptureTimeout)?;
        let timeout = Timespec::try_from(remaining).map_err(|_| Error::CaptureTimeout)?;
        let mut fds = [PollFd::new(&fd, events)];
        match poll(&mut fds, Some(&timeout)) {
            Ok(0) => return Err(Error::CaptureTimeout),
            Ok(_) => return Ok(fds[0].revents()),
            Err(rustix::io::Errno::INTR) => continue,
            Err(err) => return Err(Error::WaylandPoll(err.into())),
        }
    }
}

impl State {
    fn workspace_handle(&self, workspace: &Workspace) -> Option<ExtWorkspaceHandleV1> {
        let candidates = self.workspaces.iter().map(|(handle, name)| {
            let outputs = self
                .groups
                .iter()
                .filter(|group| group.workspaces.contains(handle))
                .flat_map(|group| {
                    self.outputs.iter().filter(|(output, _)| group.outputs.contains(output)).map(|(_, name)| name.as_str())
                })
                .collect::<Vec<_>>();
            (handle, name.as_str(), outputs)
        });
        matching_workspace(workspace, candidates).cloned()
    }
}

fn matching_workspace<'a, T>(
    workspace: &Workspace,
    candidates: impl Iterator<Item = (&'a T, &'a str, Vec<&'a str>)>,
) -> Option<&'a T> {
    let mut matches = candidates.filter(|(_, name, outputs)| {
        *name == workspace.name
            && (workspace.outputs.is_empty()
                || (workspace.outputs.len() == outputs.len()
                    && workspace.outputs.iter().all(|name| outputs.contains(&name.as_str()))))
    });
    let (handle, _, _) = matches.next()?;
    matches.next().is_none().then_some(handle)
}

impl Dispatch<wl_callback::WlCallback, u64> for State {
    fn event(
        state: &mut Self,
        _: &wl_callback::WlCallback,
        _: wl_callback::Event,
        id: &u64,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        state.synced = *id;
    }
}

impl Dispatch<wl_registry::WlRegistry, ()> for State {
    fn event(
        state: &mut Self,
        registry: &wl_registry::WlRegistry,
        event: wl_registry::Event,
        _: &(),
        _: &Connection,
        handle: &QueueHandle<Self>,
    ) {
        if let wl_registry::Event::Global { name, interface, version } = event {
            match interface.as_str() {
                "ext_workspace_manager_v1" => state.workspace_global = Some((registry.clone(), name)),
                "hyprland_workspace_image_capture_source_manager_v1" => {
                    state.source_manager = Some(registry.bind(name, 1, handle, ()))
                }
                "ext_image_copy_capture_manager_v1" => state.copy_manager = Some(registry.bind(name, 1, handle, ())),
                "wl_shm" => state.shm = Some(registry.bind(name, 1, handle, ())),
                "wl_output" if version >= 4 => state.outputs.push((registry.bind(name, 4, handle, ()), String::new())),
                _ => {}
            }
        }
    }
}

impl Dispatch<ExtWorkspaceManagerV1, ()> for State {
    event_created_child!(State, ExtWorkspaceManagerV1, [
        ext_workspace_manager_v1::EVT_WORKSPACE_OPCODE => (ExtWorkspaceHandleV1, ()),
        ext_workspace_manager_v1::EVT_WORKSPACE_GROUP_OPCODE => (ExtWorkspaceGroupHandleV1, ())
    ]);

    fn event(
        state: &mut Self,
        _: &ExtWorkspaceManagerV1,
        event: ext_workspace_manager_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            ext_workspace_manager_v1::Event::Workspace { workspace } => state.workspaces.push((workspace, String::new())),
            ext_workspace_manager_v1::Event::WorkspaceGroup { workspace_group } => {
                state.groups.push(WorkspaceGroup { handle: workspace_group, outputs: Vec::new(), workspaces: Vec::new() })
            }
            ext_workspace_manager_v1::Event::Done => state.listed = true,
            ext_workspace_manager_v1::Event::Finished => state.finished = true,
            _ => {}
        }
    }
}

impl Dispatch<ExtWorkspaceHandleV1, ()> for State {
    fn event(
        state: &mut Self,
        proxy: &ExtWorkspaceHandleV1,
        event: ext_workspace_handle_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            ext_workspace_handle_v1::Event::Name { name } => {
                if let Some((_, current)) = state.workspaces.iter_mut().find(|(handle, _)| handle == proxy) {
                    *current = name;
                }
            }
            ext_workspace_handle_v1::Event::Removed => {
                state.workspaces.retain(|(handle, _)| handle != proxy);
                for group in &mut state.groups {
                    group.workspaces.retain(|handle| handle != proxy);
                }
                proxy.destroy();
            }
            _ => {}
        }
    }
}

impl Dispatch<ExtWorkspaceGroupHandleV1, ()> for State {
    fn event(
        state: &mut Self,
        proxy: &ExtWorkspaceGroupHandleV1,
        event: ext_workspace_group_handle_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let ext_workspace_group_handle_v1::Event::Removed = event {
            state.groups.retain(|group| &group.handle != proxy);
            proxy.destroy();
            return;
        }
        let Some(group) = state.groups.iter_mut().find(|group| &group.handle == proxy) else { return };
        match event {
            ext_workspace_group_handle_v1::Event::OutputEnter { output } => group.outputs.push(output),
            ext_workspace_group_handle_v1::Event::OutputLeave { output } => group.outputs.retain(|o| o != &output),
            ext_workspace_group_handle_v1::Event::WorkspaceEnter { workspace } => group.workspaces.push(workspace),
            ext_workspace_group_handle_v1::Event::WorkspaceLeave { workspace } => {
                group.workspaces.retain(|w| w != &workspace)
            }
            _ => {}
        }
    }
}

impl Dispatch<wl_output::WlOutput, ()> for State {
    fn event(
        state: &mut Self,
        proxy: &wl_output::WlOutput,
        event: wl_output::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let wl_output::Event::Name { name } = event
            && let Some((_, current)) = state.outputs.iter_mut().find(|(handle, _)| handle == proxy)
        {
            *current = name;
        }
    }
}

impl Dispatch<ExtImageCopyCaptureSessionV1, u64> for State {
    fn event(
        state: &mut Self,
        _: &ExtImageCopyCaptureSessionV1,
        event: ext_image_copy_capture_session_v1::Event,
        generation: &u64,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if *generation != state.capture.generation {
            return;
        }
        match event {
            ext_image_copy_capture_session_v1::Event::BufferSize { width, height } => {
                state.capture.begin_constraints();
                state.capture.size = Some((width, height));
            }
            ext_image_copy_capture_session_v1::Event::ShmFormat { format } => {
                state.capture.begin_constraints();
                // Prefer ARGB when the compositor offers it.
                if let Ok(format @ (wl_shm::Format::Xrgb8888 | wl_shm::Format::Argb8888)) = format.into_result()
                    && state.capture.format != Some(wl_shm::Format::Argb8888)
                {
                    state.capture.format = Some(format);
                }
            }
            ext_image_copy_capture_session_v1::Event::DmabufDevice { .. }
            | ext_image_copy_capture_session_v1::Event::DmabufFormat { .. } => state.capture.begin_constraints(),
            ext_image_copy_capture_session_v1::Event::Done => state.capture.constrained = true,
            ext_image_copy_capture_session_v1::Event::Stopped => state.capture.failed = true,
            _ => {}
        }
    }
}

impl Dispatch<ExtImageCopyCaptureFrameV1, u64> for State {
    fn event(
        state: &mut Self,
        _: &ExtImageCopyCaptureFrameV1,
        event: ext_image_copy_capture_frame_v1::Event,
        generation: &u64,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if *generation != state.capture.generation {
            return;
        }
        match event {
            ext_image_copy_capture_frame_v1::Event::Ready => state.capture.ready = true,
            ext_image_copy_capture_frame_v1::Event::Failed { .. } => state.capture.failed = true,
            _ => {}
        }
    }
}

delegate_noop!(State: ignore wl_shm::WlShm);
delegate_noop!(State: ignore WlShmPool);
delegate_noop!(State: ignore WlBuffer);
delegate_noop!(State: ignore HyprlandWorkspaceImageCaptureSourceManagerV1);
delegate_noop!(State: ignore ExtImageCaptureSourceV1);
delegate_noop!(State: ignore ExtImageCopyCaptureManagerV1);

#[cfg(test)]
mod tests {
    use std::io::Write;

    use super::*;

    #[test]
    fn selects_unique_workspace_on_correct_output() {
        let workspace = Workspace { id: 99, name: "dev".into(), outputs: vec!["DP-1".into()] };
        let candidates = [(&1, "dev", vec!["HDMI-1"]), (&2, "dev", vec!["DP-1"])];
        assert_eq!(matching_workspace(&workspace, candidates.into_iter()), Some(&2));
        let ambiguous = [(&1, "dev", vec!["DP-1"]), (&2, "dev", vec!["DP-1"])];
        assert_eq!(matching_workspace(&workspace, ambiguous.into_iter()), None);
        let stale = [(&1, "dev", vec!["HDMI-1"])];
        assert_eq!(matching_workspace(&workspace, stale.into_iter()), None);
    }

    #[test]
    fn capture_state_clears_failed_frame() {
        let mut state = CaptureState {
            generation: 4,
            ready: true,
            failed: true,
            constrained: true,
            size: Some((1920, 1080)),
            format: Some(wl_shm::Format::Argb8888),
        };
        assert_eq!(state.reset(), 5);
        assert!(!state.ready && !state.failed && !state.constrained);
        assert!(state.size.is_none() && state.format.is_none());
    }

    #[test]
    fn constraint_batches_preserve_format_regardless_of_order() {
        let mut state = CaptureState::default();
        state.begin_constraints();
        state.format = Some(wl_shm::Format::Argb8888);
        state.begin_constraints();
        state.size = Some((800, 600));
        assert_eq!(state.format, Some(wl_shm::Format::Argb8888));
        state.constrained = true;
        state.begin_constraints();
        assert!(state.format.is_none() && state.size.is_none() && !state.constrained);
    }

    #[test]
    fn socket_timeout_and_readiness() {
        let (reader, mut writer) = std::io::pipe().unwrap();
        assert!(matches!(
            wait_for_socket(&reader, PollFlags::IN, Instant::now() + Duration::from_millis(10)),
            Err(Error::CaptureTimeout)
        ));
        writer.write_all(b"frame").unwrap();
        assert!(
            wait_for_socket(&reader, PollFlags::IN, Instant::now() + Duration::from_secs(1))
                .unwrap()
                .contains(PollFlags::IN)
        );
    }
}
