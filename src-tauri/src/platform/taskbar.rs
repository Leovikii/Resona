// SPDX-License-Identifier: GPL-3.0-only

#[cfg(target_os = "windows")]
mod windows_impl {
    use std::path::{Path, PathBuf};
    use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender, SyncSender};
    use std::sync::{Arc, Mutex, OnceLock};
    use std::thread::{self, JoinHandle};
    use std::time::Duration;

    use tauri::AppHandle;
    use windows::core::PCWSTR;
    use windows::Win32::Foundation::{BOOL, HANDLE, HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
    use windows::Win32::Graphics::Dwm::{
        DwmInvalidateIconicBitmaps, DwmSetIconicLivePreviewBitmap, DwmSetIconicThumbnail,
        DwmSetWindowAttribute, DWMWA_FORCE_ICONIC_REPRESENTATION, DWMWA_HAS_ICONIC_BITMAP,
    };
    use windows::Win32::Graphics::Gdi::{
        CreateDIBSection, DeleteObject, BITMAPINFO, BITMAPINFOHEADER, BI_RGB, DIB_RGB_COLORS,
        HBITMAP, HDC,
    };
    use windows::Win32::System::Com::{
        CoCreateInstance, CoInitializeEx, CoUninitialize, CLSCTX_INPROC_SERVER,
        COINIT_APARTMENTTHREADED,
    };
    use windows::Win32::UI::Shell::{
        DefSubclassProc, ITaskbarList3, RemoveWindowSubclass, SetWindowSubclass, TaskbarList,
        TBPF_ERROR, TBPF_NOPROGRESS, TBPF_NORMAL, TBPF_PAUSED, THBF_DISABLED, THBF_ENABLED,
        THBN_CLICKED, THB_FLAGS, THB_ICON, THB_TOOLTIP, THUMBBUTTON, THUMBBUTTONMASK,
    };
    use windows::Win32::UI::WindowsAndMessaging::{
        DestroyIcon, GetClientRect, LoadImageW, RegisterWindowMessageW, HICON, IMAGE_ICON,
        LR_LOADFROMFILE, WM_COMMAND, WM_DWMSENDICONICLIVEPREVIEWBITMAP, WM_DWMSENDICONICTHUMBNAIL,
        WM_NCDESTROY,
    };

    use crate::metadata::{read_artwork_file, Artwork};
    use crate::platform::playback_projection::NativePlaybackSnapshot;
    use crate::playback::{PlaybackEngine, PlaybackSnapshot, PlaybackStatus, RodioPlaybackEngine};

    const POLL_INTERVAL: Duration = Duration::from_millis(500);
    const PREVIOUS_BUTTON_ID: u32 = 4_001;
    const PLAY_BUTTON_ID: u32 = 4_002;
    const NEXT_BUTTON_ID: u32 = 4_003;
    const ICONIC_BITMAP_SIZES: [u32; 20] = [
        1, 16, 24, 32, 48, 64, 80, 96, 112, 120, 128, 144, 160, 176, 192, 224, 256, 320, 384, 512,
    ];

    #[derive(Clone)]
    enum TaskbarCommand {
        Previous,
        Toggle,
        Next,
        RecreateButtons,
        Render(u32),
        Shutdown,
    }

    type TaskbarReady = Result<u32, String>;

    pub struct TaskbarAdapter {
        app: AppHandle,
        hwnd: isize,
        commands: Sender<TaskbarCommand>,
        worker: Mutex<Option<JoinHandle<()>>>,
    }

    impl TaskbarAdapter {
        pub fn start(
            app: &AppHandle,
            hwnd: isize,
            engine: Arc<RodioPlaybackEngine>,
            resource_dir: PathBuf,
            projection: Receiver<NativePlaybackSnapshot>,
        ) -> Result<Self, String> {
            let (commands, receiver) = mpsc::channel();
            let (ready_sender, ready_receiver) = mpsc::sync_channel(1);
            let worker = thread::Builder::new()
                .name("resona-taskbar".to_owned())
                .spawn(move || {
                    run_taskbar(
                        hwnd,
                        engine,
                        resource_dir,
                        receiver,
                        ready_sender,
                        projection,
                    )
                })
                .map_err(|error| format!("failed to start taskbar worker: {error}"))?;

            match ready_receiver.recv_timeout(Duration::from_secs(5)) {
                Ok(Ok(taskbar_created_message)) => {
                    if let Err(error) =
                        install_message_hook(app, hwnd, commands.clone(), taskbar_created_message)
                    {
                        let _ = commands.send(TaskbarCommand::Shutdown);
                        let _ = worker.join();
                        return Err(error);
                    }
                }
                Ok(Err(error)) => {
                    let _ = worker.join();
                    return Err(error);
                }
                Err(error) => {
                    let _ = commands.send(TaskbarCommand::Shutdown);
                    let _ = worker.join();
                    return Err(format!("taskbar worker did not initialize: {error}"));
                }
            }

            Ok(Self {
                app: app.clone(),
                hwnd,
                commands,
                worker: Mutex::new(Some(worker)),
            })
        }
    }

    impl Drop for TaskbarAdapter {
        fn drop(&mut self) {
            uninstall_message_hook(&self.app, self.hwnd);
            let _ = self.commands.send(TaskbarCommand::Shutdown);
            if let Ok(mut worker) = self.worker.lock() {
                if let Some(worker) = worker.take() {
                    let _ = worker.join();
                }
            }
        }
    }

    fn run_taskbar(
        hwnd: isize,
        engine: Arc<RodioPlaybackEngine>,
        resource_dir: PathBuf,
        receiver: Receiver<TaskbarCommand>,
        ready_sender: SyncSender<TaskbarReady>,
        projection: Receiver<NativePlaybackSnapshot>,
    ) {
        struct Apartment;
        impl Drop for Apartment {
            fn drop(&mut self) {
                unsafe { CoUninitialize() };
            }
        }
        let _apartment = match unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) } {
            Ok(_) => Apartment,
            Err(error) => {
                let _ = ready_sender.send(Err(format!(
                    "failed to initialize taskbar COM apartment: {error}"
                )));
                return;
            }
        };
        let taskbar: ITaskbarList3 =
            match unsafe { CoCreateInstance(&TaskbarList, None, CLSCTX_INPROC_SERVER) } {
                Ok(taskbar) => taskbar,
                Err(error) => {
                    let _ = ready_sender.send(Err(format!(
                        "failed to create Windows taskbar integration: {error}"
                    )));
                    return;
                }
            };
        if let Err(error) = unsafe { taskbar.HrInit() } {
            let _ = ready_sender.send(Err(format!("failed to initialize taskbar API: {error}")));
            return;
        }
        let icons = match TaskbarIcons::load(&resource_dir) {
            Ok(icons) => icons,
            Err(error) => {
                let _ = ready_sender.send(Err(error));
                return;
            }
        };
        let placeholder = match load_placeholder(&resource_dir) {
            Ok(artwork) => artwork,
            Err(error) => {
                let _ = ready_sender.send(Err(error));
                return;
            }
        };
        let taskbar_created_message =
            unsafe { RegisterWindowMessageW(windows::w!("TaskbarButtonCreated")) };
        if taskbar_created_message == 0 {
            let _ = ready_sender.send(Err(
                "failed to register the TaskbarButtonCreated message".to_owned()
            ));
            return;
        }
        if ready_sender.send(Ok(taskbar_created_message)).is_err() {
            return;
        }

        let hwnd = HWND(hwnd);
        let mut buttons_registered = false;
        let mut last_projection = None;
        let mut latest_snapshot = None;
        let mut artwork = Arc::clone(&placeholder);
        loop {
            match receiver.recv_timeout(POLL_INTERVAL) {
                Ok(TaskbarCommand::Previous) => run_playback_command("previous", engine.previous()),
                Ok(TaskbarCommand::Toggle) => {
                    let result = match engine.snapshot() {
                        Ok(snapshot) if snapshot.status == PlaybackStatus::Playing => {
                            engine.pause()
                        }
                        Ok(snapshot) if snapshot.status == PlaybackStatus::Paused => {
                            engine.resume()
                        }
                        Ok(snapshot) => snapshot
                            .current_item_id
                            .map_or(Err(crate::playback::PlaybackError::NothingLoaded), |id| {
                                engine.play_queue_item(id)
                            }),
                        Err(error) => Err(error),
                    };
                    run_playback_command("play/pause", result);
                }
                Ok(TaskbarCommand::Next) => run_playback_command("next", engine.next()),
                Ok(TaskbarCommand::Render(size)) => {
                    let bitmap = create_contained_bitmap(&artwork, size, size);
                    let mut guard = hook_state()
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    if let Some(state) = guard.as_mut().filter(|state| state.hwnd == hwnd.0) {
                        state.pending.retain(|&requested| requested != size);
                        match bitmap {
                            Ok(handle) => {
                                state.bitmaps.push(Arc::new(IconicBitmap { size, handle }));
                                drop(guard);
                                invalidate_artwork(hwnd);
                            }
                            Err(error) => log::warn!("taskbar bitmap failed: {error}"),
                        }
                    } else if let Ok(handle) = bitmap {
                        unsafe { DeleteObject(handle) };
                    }
                }
                Ok(TaskbarCommand::RecreateButtons) => {
                    buttons_registered = false;
                    last_projection = None;
                }
                Ok(TaskbarCommand::Shutdown) | Err(RecvTimeoutError::Disconnected) => break,
                Err(RecvTimeoutError::Timeout) => {}
            }

            if let Some(native) = projection.try_iter().last() {
                let next_artwork = native.artwork.unwrap_or_else(|| Arc::clone(&placeholder));
                if artwork.fingerprint != next_artwork.fingerprint {
                    artwork = next_artwork;
                    let mut guard = hook_state()
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    if let Some(state) = guard.as_mut().filter(|state| state.hwnd == hwnd.0) {
                        let previous = std::mem::take(&mut state.bitmaps);
                        drop(guard);
                        drop(previous);
                        invalidate_artwork(hwnd);
                    }
                }
                latest_snapshot = Some(native.playback);
            }
            let Some(snapshot) = latest_snapshot.as_ref() else {
                continue;
            };
            let projection = TaskbarProjection::from_snapshot(snapshot);
            if !buttons_registered {
                let buttons = buttons(&projection, &icons);
                buttons_registered = unsafe { taskbar.ThumbBarAddButtons(hwnd, &buttons) }.is_ok();
                if !buttons_registered {
                    continue;
                }
            }
            if last_projection.as_ref() != Some(&projection) {
                if let Err(error) = sync_taskbar(
                    &taskbar,
                    hwnd,
                    &icons,
                    &projection,
                    last_projection.as_ref(),
                ) {
                    eprintln!("Windows taskbar projection failed: {error}");
                } else {
                    last_projection = Some(projection);
                }
            }
        }

        let _ = unsafe { taskbar.SetProgressState(hwnd, TBPF_NOPROGRESS) };
        drop(icons);
        drop(taskbar);
    }

    fn run_playback_command(
        label: &str,
        result: Result<PlaybackSnapshot, crate::playback::PlaybackError>,
    ) {
        if let Err(error) = result {
            eprintln!(
                "taskbar {label} command ignored: {}",
                error.failure().message
            );
        }
    }

    #[derive(Clone, Debug, Eq, PartialEq)]
    struct TaskbarProjection {
        status: PlaybackStatus,
        has_current: bool,
        has_previous: bool,
        has_next: bool,
        position_ms: u64,
        duration_ms: Option<u64>,
        seekable: bool,
    }

    impl TaskbarProjection {
        fn from_snapshot(snapshot: &PlaybackSnapshot) -> Self {
            let current_index = snapshot
                .current_item_id
                .and_then(|id| snapshot.queue.iter().position(|item| item.id == id));
            Self {
                status: snapshot.status,
                has_current: snapshot.current_item_id.is_some(),
                has_previous: current_index.is_some_and(|index| index > 0),
                has_next: current_index.is_some_and(|index| index + 1 < snapshot.queue.len()),
                position_ms: snapshot.position_ms,
                duration_ms: snapshot.duration_ms,
                seekable: snapshot.seekable,
            }
        }
    }

    fn sync_taskbar(
        taskbar: &ITaskbarList3,
        hwnd: HWND,
        icons: &TaskbarIcons,
        projection: &TaskbarProjection,
        previous: Option<&TaskbarProjection>,
    ) -> windows::core::Result<()> {
        let button_state = |p: &TaskbarProjection| {
            (
                p.has_current,
                p.has_previous,
                p.has_next,
                p.status == PlaybackStatus::Playing,
            )
        };
        if previous.is_some_and(|last| button_state(last) != button_state(projection)) {
            let buttons = buttons(projection, icons);
            unsafe { taskbar.ThumbBarUpdateButtons(hwnd, &buttons)? };
        }

        let progress = projection
            .duration_ms
            .filter(|duration| *duration > 0 && projection.seekable);
        let Some(duration) = progress else {
            return unsafe { taskbar.SetProgressState(hwnd, TBPF_NOPROGRESS) };
        };
        unsafe {
            taskbar.SetProgressValue(hwnd, projection.position_ms.min(duration), duration)?;
            taskbar.SetProgressState(
                hwnd,
                match projection.status {
                    PlaybackStatus::Playing => TBPF_NORMAL,
                    PlaybackStatus::Paused => TBPF_PAUSED,
                    PlaybackStatus::Failed => TBPF_ERROR,
                    PlaybackStatus::Idle | PlaybackStatus::Stopped => TBPF_NOPROGRESS,
                },
            )
        }
    }

    fn buttons(projection: &TaskbarProjection, icons: &TaskbarIcons) -> [THUMBBUTTON; 3] {
        [
            button(
                PREVIOUS_BUTTON_ID,
                icons.previous.0,
                "上一首",
                projection.has_previous,
            ),
            button(
                PLAY_BUTTON_ID,
                if projection.status == PlaybackStatus::Playing {
                    icons.pause.0
                } else {
                    icons.play.0
                },
                if projection.status == PlaybackStatus::Playing {
                    "暂停"
                } else {
                    "播放"
                },
                projection.has_current,
            ),
            button(NEXT_BUTTON_ID, icons.next.0, "下一首", projection.has_next),
        ]
    }

    fn button(id: u32, icon: HICON, tooltip_text: &str, enabled: bool) -> THUMBBUTTON {
        let mut tooltip = [0_u16; 260];
        let max_tooltip_units = tooltip.len() - 1;
        for (slot, value) in tooltip
            .iter_mut()
            .zip(tooltip_text.encode_utf16().take(max_tooltip_units))
        {
            *slot = value;
        }
        THUMBBUTTON {
            dwMask: THUMBBUTTONMASK(THB_ICON.0 | THB_TOOLTIP.0 | THB_FLAGS.0),
            iId: id,
            hIcon: icon,
            szTip: tooltip,
            dwFlags: if enabled { THBF_ENABLED } else { THBF_DISABLED },
            ..Default::default()
        }
    }

    struct TaskbarIcons {
        previous: OwnedIcon,
        play: OwnedIcon,
        pause: OwnedIcon,
        next: OwnedIcon,
    }

    // SMTC and LoadImageW need file paths even in a standalone build.
    pub(crate) fn media_resources(bundled: PathBuf, cache: &Path) -> std::io::Result<PathBuf> {
        const ASSETS: &[(&str, &[u8])] = &[
            (
                "default-artwork.png",
                include_bytes!("../../icons/default-artwork.png"),
            ),
            (
                "taskbar-previous.ico",
                include_bytes!("../../icons/taskbar-previous.ico"),
            ),
            (
                "taskbar-play.ico",
                include_bytes!("../../icons/taskbar-play.ico"),
            ),
            (
                "taskbar-pause.ico",
                include_bytes!("../../icons/taskbar-pause.ico"),
            ),
            (
                "taskbar-next.ico",
                include_bytes!("../../icons/taskbar-next.ico"),
            ),
        ];
        if ASSETS
            .iter()
            .all(|(name, _)| bundled.join("icons").join(name).is_file())
        {
            return Ok(bundled);
        }
        let root = cache.join("media-resources");
        for &(name, bytes) in ASSETS {
            let file = root.join("icons").join(name);
            if !std::fs::metadata(&file).is_ok_and(|m| m.len() == bytes.len() as u64)
                || std::fs::read(&file).as_deref().ok() != Some(bytes)
            {
                crate::stored_state::write(&file, bytes)?;
            }
        }
        Ok(root)
    }

    impl TaskbarIcons {
        fn load(resource_dir: &Path) -> Result<Self, String> {
            let icons = resource_dir.join("icons");
            Ok(Self {
                previous: load_icon(&icons.join("taskbar-previous.ico"))?,
                play: load_icon(&icons.join("taskbar-play.ico"))?,
                pause: load_icon(&icons.join("taskbar-pause.ico"))?,
                next: load_icon(&icons.join("taskbar-next.ico"))?,
            })
        }
    }

    fn load_placeholder(resource_dir: &Path) -> Result<Arc<Artwork>, String> {
        read_artwork_file(&resource_dir.join("icons/default-artwork.png"))
            .map_err(|error| format!("failed to load taskbar artwork placeholder: {error}"))
    }

    struct OwnedIcon(HICON);

    impl Drop for OwnedIcon {
        fn drop(&mut self) {
            unsafe { DestroyIcon(self.0) };
        }
    }

    fn load_icon(path: &Path) -> Result<OwnedIcon, String> {
        let wide: Vec<u16> = path.as_os_str().encode_wide().chain(Some(0)).collect();
        let handle = unsafe {
            LoadImageW(
                None,
                PCWSTR(wide.as_ptr()),
                IMAGE_ICON,
                0,
                0,
                LR_LOADFROMFILE,
            )
        }
        .map_err(|error| format!("failed to load taskbar icon {}: {error}", path.display()))?;
        Ok(OwnedIcon(HICON(handle.0)))
    }

    use std::os::windows::ffi::OsStrExt;

    const TASKBAR_SUBCLASS: usize = 0x52535442;

    struct HookState {
        bitmaps: Vec<Arc<IconicBitmap>>,
        pending: Vec<u32>,
        hwnd: isize,
        commands: Sender<TaskbarCommand>,
        taskbar_created_message: u32,
    }

    struct IconicBitmap {
        size: u32,
        handle: HBITMAP,
    }

    impl Drop for IconicBitmap {
        fn drop(&mut self) {
            unsafe { DeleteObject(self.handle) };
        }
    }

    fn hook_state() -> &'static Mutex<Option<HookState>> {
        static STATE: OnceLock<Mutex<Option<HookState>>> = OnceLock::new();
        STATE.get_or_init(|| Mutex::new(None))
    }

    fn install_message_hook(
        app: &AppHandle,
        hwnd: isize,
        commands: Sender<TaskbarCommand>,
        taskbar_created_message: u32,
    ) -> Result<(), String> {
        let (sender, receiver) = mpsc::sync_channel(1);
        app.run_on_main_thread(move || {
            let result = install_message_hook_on_main(hwnd, commands, taskbar_created_message);
            let _ = sender.send(result);
        })
        .map_err(|error| format!("failed to dispatch taskbar message hook: {error}"))?;
        receiver
            .recv_timeout(Duration::from_secs(5))
            .map_err(|error| format!("taskbar message hook did not initialize: {error}"))?
    }

    fn install_message_hook_on_main(
        hwnd: isize,
        commands: Sender<TaskbarCommand>,
        taskbar_created_message: u32,
    ) -> Result<(), String> {
        let mut state = hook_state()
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if state.is_some() {
            return Err("taskbar message hook is already installed".to_owned());
        }
        let enabled = BOOL(1);
        unsafe {
            DwmSetWindowAttribute(
                HWND(hwnd),
                DWMWA_FORCE_ICONIC_REPRESENTATION,
                std::ptr::addr_of!(enabled).cast(),
                std::mem::size_of::<BOOL>() as u32,
            )
            .map_err(|error| format!("failed to enable iconic representation: {error}"))?;
            DwmSetWindowAttribute(
                HWND(hwnd),
                DWMWA_HAS_ICONIC_BITMAP,
                std::ptr::addr_of!(enabled).cast(),
                std::mem::size_of::<BOOL>() as u32,
            )
            .map_err(|error| format!("failed to enable iconic bitmap: {error}"))?;
        }
        if !unsafe { SetWindowSubclass(HWND(hwnd), Some(taskbar_window_proc), TASKBAR_SUBCLASS, 0) }
            .as_bool()
        {
            return Err(format!(
                "failed to subclass the main window for taskbar buttons: {}",
                windows::core::Error::from_win32()
            ));
        }
        *state = Some(HookState {
            hwnd,
            commands,
            taskbar_created_message,
            bitmaps: Vec::new(),
            pending: Vec::new(),
        });
        Ok(())
    }

    fn invalidate_artwork(hwnd: HWND) {
        if let Err(error) = unsafe { DwmInvalidateIconicBitmaps(hwnd) } {
            log::warn!("taskbar artwork refresh failed: {error}");
        }
    }

    fn uninstall_message_hook(app: &AppHandle, hwnd: isize) {
        let (sender, receiver) = mpsc::sync_channel(1);
        if app
            .run_on_main_thread(move || {
                let mut state = hook_state()
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                if state.as_ref().is_some_and(|hook| hook.hwnd == hwnd) {
                    state.take();
                    drop(state);
                    unsafe {
                        RemoveWindowSubclass(
                            HWND(hwnd),
                            Some(taskbar_window_proc),
                            TASKBAR_SUBCLASS,
                        )
                    };
                }
                let _ = sender.send(());
            })
            .is_ok()
        {
            let _ = receiver.recv_timeout(Duration::from_secs(2));
        }
    }

    unsafe extern "system" fn taskbar_window_proc(
        hwnd: HWND,
        message: u32,
        wparam: WPARAM,
        lparam: LPARAM,
        subclass: usize,
        _: usize,
    ) -> LRESULT {
        if message == WM_NCDESTROY {
            RemoveWindowSubclass(hwnd, Some(taskbar_window_proc), subclass);
            let mut state = hook_state()
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if state.as_ref().is_some_and(|hook| hook.hwnd == hwnd.0) {
                state.take();
            }
            drop(state);
            return DefSubclassProc(hwnd, message, wparam, lparam);
        }
        let (command, iconic_bitmap, live_preview, live_preview_origin, iconic_message) = {
            let mut guard = hook_state()
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let Some(state) = guard.as_mut().filter(|state| state.hwnd == hwnd.0) else {
                drop(guard);
                return DefSubclassProc(hwnd, message, wparam, lparam);
            };
            let command = if message == state.taskbar_created_message {
                Some(TaskbarCommand::RecreateButtons)
            } else if message == WM_COMMAND && ((wparam.0 >> 16) & 0xffff) as u32 == THBN_CLICKED {
                match (wparam.0 & 0xffff) as u32 {
                    PREVIOUS_BUTTON_ID => Some(TaskbarCommand::Previous),
                    PLAY_BUTTON_ID => Some(TaskbarCommand::Toggle),
                    NEXT_BUTTON_ID => Some(TaskbarCommand::Next),
                    _ => None,
                }
            } else {
                None
            };
            if let Some(command) = command.as_ref() {
                let _ = state.commands.send(command.clone());
            }
            let request = if message == WM_DWMSENDICONICTHUMBNAIL {
                let width = ((lparam.0 >> 16) & 0xffff) as u32;
                let height = (lparam.0 & 0xffff) as u32;
                Some((width.min(height).max(1), false, None))
            } else if message == WM_DWMSENDICONICLIVEPREVIEWBITMAP {
                let mut client = RECT::default();
                GetClientRect(hwnd, &mut client).as_bool().then(|| {
                    let width = (client.right - client.left).max(1) as u32;
                    let height = (client.bottom - client.top).max(1) as u32;
                    let max_side = width.min(height).min(512);
                    (max_side, true, Some((width, height)))
                })
            } else {
                None
            };
            let iconic_bitmap = request
                .as_ref()
                .and_then(|(max_side, _, _)| select_iconic_bitmap(state, *max_side));
            let iconic_message = request.is_some();
            let live_preview = request.as_ref().is_some_and(|(_, live, _)| *live);
            let live_preview_origin = request
                .as_ref()
                .and_then(|(_, _, client)| *client)
                .zip(iconic_bitmap.as_ref())
                .map(|((width, height), bitmap)| POINT {
                    x: ((width - bitmap.size) / 2) as i32,
                    y: ((height - bitmap.size) / 2) as i32,
                });
            (
                command.is_some(),
                iconic_bitmap,
                live_preview,
                live_preview_origin,
                iconic_message,
            )
        };
        if let Some(bitmap) = iconic_bitmap {
            let result = unsafe {
                if live_preview {
                    DwmSetIconicLivePreviewBitmap(
                        hwnd,
                        bitmap.handle,
                        live_preview_origin.as_ref().map(std::ptr::from_ref),
                        0,
                    )
                } else {
                    DwmSetIconicThumbnail(hwnd, bitmap.handle, 0)
                }
            };
            if result.is_ok() {
                return LRESULT(0);
            }
        }
        if iconic_message {
            return LRESULT(0);
        }
        if command {
            return LRESULT(0);
        }
        DefSubclassProc(hwnd, message, wparam, lparam)
    }

    fn select_iconic_bitmap(state: &mut HookState, max_side: u32) -> Option<Arc<IconicBitmap>> {
        let size = select_iconic_bitmap_size(&ICONIC_BITMAP_SIZES, max_side)?;
        if let Some(bitmap) = state.bitmaps.iter().find(|bitmap| bitmap.size == size) {
            return Some(Arc::clone(bitmap));
        }
        if !state.pending.contains(&size)
            && state.commands.send(TaskbarCommand::Render(size)).is_ok()
        {
            state.pending.push(size);
        }
        None
    }

    fn select_iconic_bitmap_size(available: &[u32], max_side: u32) -> Option<u32> {
        available
            .iter()
            .copied()
            .filter(|size| *size <= max_side)
            .max()
            .or_else(|| available.iter().copied().min())
    }

    fn create_contained_bitmap(
        artwork: &Artwork,
        width: u32,
        height: u32,
    ) -> Result<HBITMAP, String> {
        let info = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: width as i32,
                biHeight: -(height as i32),
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB,
                ..Default::default()
            },
            ..Default::default()
        };
        let mut bits = std::ptr::null_mut();
        let bitmap =
            unsafe { CreateDIBSection(HDC(0), &info, DIB_RGB_COLORS, &mut bits, HANDLE(0), 0) }
                .map_err(|error| error.to_string())?;
        if bits.is_null() {
            unsafe { DeleteObject(bitmap) };
            return Err("taskbar bitmap has no pixel buffer".to_owned());
        }

        let pixels = unsafe {
            std::slice::from_raw_parts_mut(bits.cast::<u8>(), (width * height * 4) as usize)
        };
        for pixel in pixels.as_chunks_mut::<4>().0 {
            pixel.copy_from_slice(&[35, 34, 32, 255]);
        }

        let source_width = artwork.width.max(1);
        let source_height = artwork.height.max(1);
        let (draw_width, draw_height) = if u64::from(width) * u64::from(source_height)
            <= u64::from(height) * u64::from(source_width)
        {
            (
                width,
                (u64::from(width) * u64::from(source_height) / u64::from(source_width)) as u32,
            )
        } else {
            (
                (u64::from(height) * u64::from(source_width) / u64::from(source_height)) as u32,
                height,
            )
        };
        let offset_x = (width - draw_width) / 2;
        let offset_y = (height - draw_height) / 2;
        for y in 0..draw_height {
            let source_y =
                (u64::from(y) * u64::from(source_height) / u64::from(draw_height)) as u32;
            for x in 0..draw_width {
                let source_x =
                    (u64::from(x) * u64::from(source_width) / u64::from(draw_width)) as u32;
                let source_index = ((source_y * source_width + source_x) * 4) as usize;
                let target_index = (((offset_y + y) * width + offset_x + x) * 4) as usize;
                let alpha = u16::from(artwork.bgra[source_index + 3]);
                for channel in 0..3 {
                    let foreground = u16::from(artwork.bgra[source_index + channel]);
                    let background = u16::from(pixels[target_index + channel]);
                    pixels[target_index + channel] =
                        ((foreground * alpha + background * (255 - alpha)) / 255) as u8;
                }
                pixels[target_index + 3] = 255;
            }
        }
        Ok(bitmap)
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn standalone_media_resources_load_and_repair_cached_files() {
            let temp = tempfile::tempdir().unwrap();
            let resolve = || media_resources(temp.path().join("empty"), temp.path()).unwrap();
            let root = resolve();
            let icon = root.join("icons/taskbar-play.ico");
            std::fs::write(&icon, b"bad").unwrap();
            TaskbarIcons::load(&resolve()).unwrap();
            load_placeholder(&root).unwrap();
            assert_eq!(media_resources(root.clone(), temp.path()).unwrap(), root);
        }

        fn snapshot() -> PlaybackSnapshot {
            PlaybackSnapshot {
                status: PlaybackStatus::Playing,
                path: Some("track.flac".to_owned()),
                position_ms: 4_000,
                duration_ms: Some(10_000),
                seekable: true,
                ..PlaybackSnapshot::default()
            }
        }

        #[test]
        fn progress_requires_a_seekable_duration() {
            let mut snapshot = snapshot();
            let projection = TaskbarProjection::from_snapshot(&snapshot);
            assert_eq!(projection.duration_ms, Some(10_000));
            assert!(projection.seekable);

            snapshot.seekable = false;
            assert!(!TaskbarProjection::from_snapshot(&snapshot).seekable);
            snapshot.seekable = true;
            snapshot.duration_ms = None;
            assert_eq!(
                TaskbarProjection::from_snapshot(&snapshot).duration_ms,
                None
            );
        }

        #[test]
        fn iconic_requests_are_lazy_and_coalesced_per_size() {
            let (commands, receiver) = mpsc::channel();
            let mut state = HookState {
                hwnd: 0,
                commands,
                taskbar_created_message: 0,
                bitmaps: vec![],
                pending: vec![],
            };
            assert!(select_iconic_bitmap(&mut state, 180).is_none());
            assert!(select_iconic_bitmap(&mut state, 181).is_none());
            assert!(matches!(
                receiver.try_recv(),
                Ok(TaskbarCommand::Render(176))
            ));
            assert!(receiver.try_recv().is_err());
        }

        #[test]
        fn iconic_bitmap_selection_never_exceeds_the_requested_bounds() {
            let available = [
                1, 16, 24, 32, 48, 64, 80, 96, 112, 120, 128, 144, 160, 176, 192, 224, 256, 320,
                384, 512,
            ];

            assert_eq!(select_iconic_bitmap_size(&available, 180), Some(176));
            assert_eq!(select_iconic_bitmap_size(&available, 512), Some(512));
            assert_eq!(select_iconic_bitmap_size(&available, 24), Some(24));
            assert_eq!(select_iconic_bitmap_size(&[], 180), None);
        }
    }
}

#[cfg(target_os = "windows")]
pub(crate) use windows_impl::media_resources;
#[cfg(target_os = "windows")]
pub use windows_impl::TaskbarAdapter;
