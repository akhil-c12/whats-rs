//! What each operating system does differently.
use crate::engine::Command;
use crate::protocol::{CallDirection, CallPhase};
use std::path::{Path, PathBuf};
use tokio::sync::mpsc::UnboundedSender;

/// Where chats and the login are kept.
pub fn data_dir() -> PathBuf {
    if let Some(d) = std::env::var_os("DAK_DATA") {
        return d.into();
    }
    let var = |k| std::env::var_os(k).map(PathBuf::from);
    let base = if cfg!(windows) {
        var("LOCALAPPDATA")
    } else if cfg!(target_os = "macos") {
        var("HOME").map(|h| h.join("Library/Application Support"))
    } else {
        var("XDG_DATA_HOME").or_else(|| var("HOME").map(|h| h.join(".local/share")))
    };
    base.unwrap_or_else(|| PathBuf::from(".")).join("Dak")
}

/// Types that show something. Anything else could run something, and came from
/// someone else, so it is only pointed at in its folder.
fn harmless(path: &Path) -> bool {
    const TYPES: &[&str] = &["jpg", "jpeg", "png", "webp", "gif", "mp4", "mp3", "ogg", "m4a", "wav", "pdf", "txt", "csv", "docx", "xlsx", "pptx"];
    path.extension().and_then(|e| e.to_str()).is_some_and(|e| TYPES.contains(&e.to_ascii_lowercase().as_str()))
}

pub fn open(path: &str) -> std::io::Result<()> {
    use std::process::Command;
    let path = Path::new(path);
    let folder = path.parent().unwrap_or(path);
    let target = if harmless(path) { path } else { folder };
    let mut c = if cfg!(windows) {
        let mut c = Command::new("explorer.exe");
        if target == folder {
            c.arg(format!("/select,{}", path.display()));
        } else {
            c.arg(target);
        }
        c
    } else {
        let mut c = Command::new(if cfg!(target_os = "macos") { "open" } else { "xdg-open" });
        c.arg(target);
        c
    };
    c.spawn().map(drop)
}

/// Opens a web page in the browser. Anything else a message links to is ignored.
pub fn browse(url: &str) -> std::io::Result<()> {
    let url = if url.starts_with("www.") { format!("https://{url}") } else { url.to_owned() };
    let lower = url.to_ascii_lowercase();
    if !(lower.starts_with("https://") || lower.starts_with("http://")) || url.chars().any(|c| c.is_control() || c.is_whitespace() || c == '"') {
        return Ok(());
    }
    let mut c = if cfg!(windows) {
        let mut c = std::process::Command::new("rundll32.exe");
        c.arg("url.dll,FileProtocolHandler");
        c
    } else {
        std::process::Command::new(if cfg!(target_os = "macos") { "open" } else { "xdg-open" })
    };
    c.arg(url).spawn().map(drop)
}

#[cfg(windows)]
const APP_ID: &str = "dev.dak.Dak";

/// A small PNG of the app mark, used as the call notification's branding image.
#[cfg(windows)]
pub(crate) fn brand_icon() -> Option<PathBuf> {
    let dir = data_dir();
    std::fs::create_dir_all(&dir).ok()?;
    let path = dir.join("call-brand.png");
    let bytes: &[u8] = include_bytes!("../assets/icon.png");
    if std::fs::read(&path).map_or(true, |old| old != bytes) {
        std::fs::write(&path, bytes).ok()?;
    }
    Some(path)
}

/// Windows shows the name of a registered app on notifications.
pub fn register() {
    #[cfg(windows)]
    if let Ok(k) = windows_registry::CURRENT_USER.create(format!("Software\\Classes\\AppUserModelId\\{APP_ID}")) {
        let _ = k.set_string("DisplayName", "whats-rs");
        let _ = k.set_string("IconBackgroundColor", "FF10733F");
        if let Some(icon) = brand_icon() {
            let _ = k.set_string("IconUri", &icon.to_string_lossy());
        }
    }
}

/// What Windows needs to know about the call on screen.
#[derive(Debug, Clone)]
pub struct CallSnapshot {
    pub id: String,
    pub direction: CallDirection,
    pub phase: CallPhase,
    pub video: bool,
    pub video_on: bool,
    pub muted: bool,
    pub since: Option<i64>,
    /// Caller or contact name, already made generic when the app is locked.
    pub name: String,
    /// Phone number (or empty for groups, hidden numbers and call links).
    pub number: String,
    /// JPEG or PNG avatar for Windows' call UI and call notification.
    pub image: Option<PathBuf>,
    pub group: bool,
}

/// Keeps Windows' call platform (incoming call notification, call state and
/// system call UI when available) in step with the call on screen.
///
/// On Windows, the call is registered with `VoipCallCoordinator` from start to
/// finish: `RequestNewAppInitiatedCall` for incoming calls (with our own
/// Windows call notification carrying Accept/Decline buttons), then
/// `NotifyCallAccepted`/`NotifyCallActive`/`NotifyMuted` and `NotifyCallEnded`.
/// It is a no-op in tests and on other systems.
pub struct WindowsCall {
    commands: UnboundedSender<Command>,
    #[cfg(windows)]
    inner: win::Inner,
}

impl WindowsCall {
    pub fn new(commands: UnboundedSender<Command>) -> Self {
        #[cfg(windows)]
        let inner = win::Inner::new(commands.clone());
        Self {
            commands,
            #[cfg(windows)]
            inner,
        }
    }

    pub fn update(&mut self, snapshot: Option<CallSnapshot>) {
        let _ = &self.commands;
        #[cfg(windows)]
        self.inner.update(snapshot);
        #[cfg(not(windows))]
        let _ = snapshot;
    }

    /// The app window's native handle, for the Windows taskbar call badge.
    pub fn set_window(&mut self, hwnd: isize) {
        #[cfg(windows)]
        self.inner.set_window(hwnd);
        #[cfg(not(windows))]
        let _ = hwnd;
    }
}

#[cfg(windows)]
mod win {
    use super::*;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::{Arc, Mutex};
    use windows::ApplicationModel::Calls::{
        CallAnswerEventArgs, CallRejectEventArgs, CallStateChangeEventArgs, MuteChangeEventArgs,
        VoipCallCoordinator, VoipPhoneCall, VoipPhoneCallMedia,
    };
    use windows::Data::Xml::Dom::XmlDocument;
    use windows::Foundation::{DateTime, TypedEventHandler};
    use windows::UI::Notifications::{
        ToastActivatedEventArgs, ToastNotification, ToastNotificationManager, ToastNotifier,
    };
    use windows::Win32::Foundation::HWND;
    use windows::Win32::System::Com::{CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED, CoCreateInstance, CoInitializeEx};
    use windows::Win32::UI::Shell::ITaskbarList3;
    use windows::Win32::UI::WindowsAndMessaging::{CreateIconFromResourceEx, DestroyIcon, HICON, LR_DEFAULTCOLOR};
    use windows::core::{GUID, HSTRING, IInspectable, Interface, PCWSTR, Ref};

    const TOAST_TAG: &str = "dak-call";
    const TOAST_GROUP: &str = "dak-calls";
    const SERVICE: &str = "whats-rs";

    fn log_call(what: &str, error: impl std::fmt::Display) {
        crate::platform::log_call(what, &error.to_string());
    }

    fn clean(value: &str, fallback: &str, max_chars: usize) -> String {
        let cleaned: String = value.chars().filter(|c| !c.is_control()).take(max_chars).collect();
        let trimmed = cleaned.trim();
        if trimmed.is_empty() { fallback.to_owned() } else { trimmed.to_owned() }
    }

    pub(super) fn xml_escape(value: &str) -> String {
        let mut out = String::with_capacity(value.len());
        for c in value.chars() {
            match c {
                '&' => out.push_str("&amp;"),
                '<' => out.push_str("&lt;"),
                '>' => out.push_str("&gt;"),
                '"' => out.push_str("&quot;"),
                '\'' => out.push_str("&apos;"),
                _ => out.push(c),
            }
        }
        out
    }

    /// A `file:///` URI that Windows toast XML and the call UI accept.
    pub(super) fn file_uri(path: &Path) -> String {
        let full = std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
        let mut text = full.to_string_lossy().replace('\\', "/");
        if let Some(rest) = text.strip_prefix("//?/UNC/") {
            text = format!("//{rest}");
        } else if let Some(rest) = text.strip_prefix("//?/") {
            text = rest.to_owned();
        }
        let mut encoded = String::with_capacity(text.len() + 8);
        for b in text.bytes() {
            if b.is_ascii_alphanumeric() || b"-._~/:".contains(&b) {
                encoded.push(b as char);
            } else {
                encoded.push_str(&format!("%{b:02X}"));
            }
        }
        if encoded.starts_with("//") {
            format!("file:{encoded}")
        } else {
            format!("file:///{}", encoded.trim_start_matches('/'))
        }
    }

    pub(super) fn toast_xml(s: &CallSnapshot, image: Option<&Path>) -> String {
        let caller = xml_escape(&clean(&s.name, "Unknown caller", 128));
        let number = clean(&s.number, "", 128);
        let kind = if s.group {
            "Incoming group call"
        } else if s.video {
            "Incoming video call"
        } else {
            "Incoming voice call"
        };
        let line = if number.is_empty() || number == caller {
            kind.to_owned()
        } else {
            format!("{kind} · {number}")
        };
        let line = xml_escape(&line);
        let id = xml_escape(&s.id);
        let accept = if s.video { "accept-video" } else { "accept-voice" };
        let picture = image.map_or_else(String::new, |p| {
            format!(r#"<image placement="appLogoOverride" hint-crop="circle" src="{}"/>"#, xml_escape(&file_uri(p)))
        });
        format!(
            r#"<toast scenario="incomingCall" launch="dak-call|{id}"><visual><binding template="ToastGeneric"><text>{caller}</text><text>{line}</text><text placement="attribution">whats-rs</text>{picture}</binding></visual><actions><action content="Decline" arguments="decline|{id}" activationType="foreground"/><action content="Accept" arguments="{accept}|{id}" activationType="foreground"/></actions><audio src="ms-winsoundevent:Notification.Looping.Call" loop="true"/></toast>"#
        )
    }

    pub(super) fn toast_command(arguments: &str) -> Option<Command> {
        let (action, id) = arguments.split_once('|')?;
        if id.is_empty() { return None; }
        match action {
            "decline" => Some(Command::Decline { id: id.to_owned() }),
            "accept-video" => Some(Command::Answer { id: id.to_owned(), video: true }),
            "accept-voice" => Some(Command::Answer { id: id.to_owned(), video: false }),
            _ => None,
        }
    }

    fn toast_image(s: &CallSnapshot) -> Option<PathBuf> {
        s.image.as_deref().and_then(notification_photo).or_else(brand_icon)
    }

    fn media_for(s: &CallSnapshot, sending_video: bool) -> VoipPhoneCallMedia {
        let mut media = VoipPhoneCallMedia::Audio;
        if s.video && sending_video {
            media |= VoipPhoneCallMedia::Video;
        }
        media
    }

    #[derive(Default)]
    struct Flags {
        /// An answer has been accepted by us or the system (so no duplicate Answer command).
        answered: AtomicBool,
        /// The system was told (or confirmed through AnswerRequested) that the call is active.
        active: AtomicBool,
        ended: AtomicBool,
        muted: AtomicBool,
    }

    struct Shared {
        id: String,
        flags: Arc<Flags>,
    }

    struct Active {
        call: VoipPhoneCall,
        info: CallSnapshot,
        flags: Arc<Flags>,
        accepted_notified: bool,
        start_time_set: bool,
    }

    struct Notice {
        id: String,
        notifier: ToastNotifier,
        notification: ToastNotification,
    }

    const CLSID_TASKBAR_LIST: GUID = GUID::from_u128(0x56fdf344_fd6d_11d0_958a_006097c9a090);

    struct Taskbar {
        hwnd: isize,
        list: ITaskbarList3,
        overlay: Option<HICON>,
        shown: Option<String>,
    }

    unsafe fn create_taskbar() -> Option<ITaskbarList3> {
        // The UI thread is the process lifetime; S_FALSE (already initialized) and
        // a different existing apartment are both harmless here.
        let _ = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) };
        let list: ITaskbarList3 = unsafe { CoCreateInstance(&CLSID_TASKBAR_LIST, None, CLSCTX_INPROC_SERVER) }.ok()?;
        unsafe { list.HrInit() }.ok()?;
        Some(list)
    }

    /// The small green call badge shown over whats-rs's taskbar icon.
    pub(super) fn overlay_icon() -> Option<HICON> {
        const ICO: &[u8] = include_bytes!("../assets/icons/call-overlay.ico");
        if ICO.len() < 22 || u16::from_le_bytes([ICO[4], ICO[5]]) == 0 { return None; }
        let size = u32::from_le_bytes(ICO[14..18].try_into().ok()?) as usize;
        let offset = u32::from_le_bytes(ICO[18..22].try_into().ok()?) as usize;
        let data = ICO.get(offset..offset.checked_add(size)?)?;
        unsafe { CreateIconFromResourceEx(data, true, 0x0003_0000, 0, 0, LR_DEFAULTCOLOR) }.ok()
    }

    pub(super) struct Inner {
        tx: UnboundedSender<Command>,
        coordinator: Option<VoipCallCoordinator>,
        shared: Arc<Mutex<Option<Shared>>>,
        current: Option<Active>,
        notice: Option<Notice>,
        shown: Option<CallSnapshot>,
        taskbar: Option<Taskbar>,
        disabled: bool,
        _mute_token: Option<i64>,
    }

    impl Inner {
        pub(super) fn new(tx: UnboundedSender<Command>) -> Self {
            let shared: Arc<Mutex<Option<Shared>>> = Arc::new(Mutex::new(None));
            let mut out = Self { tx, coordinator: None, shared, current: None, notice: None, shown: None, taskbar: None, disabled: cfg!(test), _mute_token: None };
            if out.disabled { return out; }
            let Ok(coordinator) = VoipCallCoordinator::GetDefault() else { return out; };
            let mute_tx = out.tx.clone();
            let mute_shared = out.shared.clone();
            let token = coordinator.MuteStateChanged(&TypedEventHandler::<VoipCallCoordinator, MuteChangeEventArgs>::new(
                move |_: Ref<VoipCallCoordinator>, args: Ref<MuteChangeEventArgs>| {
                    let muted = args.as_ref().and_then(|a| a.Muted().ok()).unwrap_or(false);
                    if let Ok(guard) = mute_shared.lock()
                        && let Some(shared) = guard.as_ref()
                        && shared.flags.muted.swap(muted, Ordering::SeqCst) != muted
                    {
                        let _ = mute_tx.send(Command::MuteCall { id: shared.id.clone(), muted });
                    }
                    Ok(())
                },
            )).ok();
            out.coordinator = Some(coordinator);
            out._mute_token = token;
            out
        }

        pub(super) fn set_window(&mut self, hwnd: isize) {
            if self.disabled || hwnd == 0 { return; }
            if let Some(old) = self.taskbar.take()
                && let Some(icon) = old.overlay
            {
                unsafe { let _ = DestroyIcon(icon); }
            }
            // ITaskbarList3 belongs to the window's thread; create it on the first call.
            if let Some(list) = unsafe { create_taskbar() } {
                self.taskbar = Some(Taskbar { hwnd, list, overlay: None, shown: None });
                self.refresh_taskbar();
            }
        }

        fn refresh_taskbar(&mut self) {
            let Some(taskbar) = self.taskbar.as_mut() else { return; };
            let hwnd = HWND(taskbar.hwnd as *mut core::ffi::c_void);
            let Some(s) = self.shown.as_ref().filter(|s| s.phase != CallPhase::Ended) else {
                if taskbar.shown.take().is_some() {
                    unsafe {
                        let _ = taskbar.list.SetOverlayIcon(hwnd, HICON::default(), windows::core::w!(""));
                        let _ = taskbar.list.SetThumbnailTooltip(hwnd, windows::core::w!(""));
                    }
                }
                return;
            };
            let ringing = s.phase == CallPhase::Ringing && s.direction == CallDirection::Incoming;
            let outgoing_ringing = s.direction == CallDirection::Outgoing && matches!(s.phase, CallPhase::Offering | CallPhase::Ringing);
            let (description, tooltip) = if ringing {
                ("Incoming call", format!("whats-rs — incoming call from {}", s.name.trim()))
            } else if outgoing_ringing {
                ("Calling", format!("whats-rs — calling {}", s.name.trim()))
            } else if s.phase == CallPhase::Waiting {
                ("Call in progress", "whats-rs — waiting to join a call".to_owned())
            } else {
                ("Call in progress", format!("whats-rs — call with {}", s.name.trim()))
            };
            let signature = format!("{description}|{tooltip}");
            if taskbar.shown.as_deref() == Some(signature.as_str()) { return; }
            taskbar.shown = Some(signature);
            if taskbar.overlay.is_none() {
                taskbar.overlay = overlay_icon();
            }
            let desc: Vec<u16> = description.encode_utf16().chain(std::iter::once(0)).collect();
            let tip: Vec<u16> = tooltip.encode_utf16().chain(std::iter::once(0)).collect();
            let icon = taskbar.overlay.unwrap_or_default();
            unsafe {
                let _ = taskbar.list.SetOverlayIcon(hwnd, icon, PCWSTR(desc.as_ptr()));
                let _ = taskbar.list.SetThumbnailTooltip(hwnd, PCWSTR(tip.as_ptr()));
            }
        }

        pub(super) fn update(&mut self, snapshot: Option<CallSnapshot>) {
            if self.disabled { return; }
            self.shown = snapshot.as_ref().filter(|s| s.phase != CallPhase::Ended).cloned();
            self.refresh_taskbar();
            let Some(snapshot) = snapshot else {
                self.finish();
                return;
            };
            // A new call replaces any leftover one.
            if self.current.as_ref().is_some_and(|a| a.info.id != snapshot.id) || self.notice.as_ref().is_some_and(|n| n.id != snapshot.id) {
                self.finish();
            }
            if snapshot.phase == CallPhase::Ended {
                self.hide_notice();
                self.end_current();
                return;
            }
            let ringing_incoming = snapshot.phase == CallPhase::Ringing && snapshot.direction == CallDirection::Incoming;
            if ringing_incoming && self.notice.as_ref().is_none_or(|n| n.id != snapshot.id) {
                self.show_notice(&snapshot);
            }
            if self.current.as_ref().is_none_or(|a| a.info.id != snapshot.id) {
                self.start_call(&snapshot);
            }
            let coordinator = self.coordinator.clone();
            if let Some(active) = self.current.as_mut() {
                Self::advance(coordinator.as_ref(), active, snapshot);
            }
            if !ringing_incoming {
                self.hide_notice();
            }
        }

        fn start_call(&mut self, s: &CallSnapshot) {
            let Some(coordinator) = self.coordinator.clone() else { return; };
            let name = clean(&s.name, if s.direction == CallDirection::Incoming { "Unknown caller" } else { "Unknown" }, 128);
            let number = clean(&s.number, "", 128);
            let context = clean(&format!("dak:call:{}", s.id), "dak:call", 128);
            let incoming = s.direction == CallDirection::Incoming;
            let media = media_for(s, s.video);
            let created = if incoming {
                coordinator.RequestNewAppInitiatedCall(
                    &HSTRING::from(context), &HSTRING::from(name), &HSTRING::from(number), &HSTRING::from(SERVICE), media,
                )
            } else {
                coordinator.RequestNewOutgoingCall(&HSTRING::from(context), &HSTRING::from(name), &HSTRING::from(SERVICE), media)
            };
            let call = match created {
                Ok(call) => call,
                Err(error) => {
                    log_call("registering the call with Windows", error);
                    return;
                }
            };
            let flags = Arc::new(Flags::default());
            flags.muted.store(s.muted, Ordering::SeqCst);
            let id = s.id.clone();
            let send_video = s.video;

            // The system asks for the call to end (from its own UI or a headset button).
            {
                let handler_call = call.clone();
                let flags = flags.clone();
                let tx = self.tx.clone();
                let id = id.clone();
                let _ = call.EndRequested(&TypedEventHandler::<VoipPhoneCall, CallStateChangeEventArgs>::new(
                    move |_: Ref<VoipPhoneCall>, _: Ref<CallStateChangeEventArgs>| {
                        if !flags.ended.swap(true, Ordering::SeqCst) {
                            let _ = handler_call.NotifyCallEnded();
                            flags.active.store(false, Ordering::SeqCst);
                            let command = if incoming && !flags.answered.load(Ordering::SeqCst) {
                                Command::Decline { id: id.clone() }
                            } else {
                                Command::Hangup { id: id.clone() }
                            };
                            let _ = tx.send(command);
                        }
                        Ok(())
                    },
                ));
            }

            if incoming {
                // The user answered from Windows' call UI or a headset. After this event
                // Windows requires NotifyCallActive within five seconds.
                {
                    let handler_call = call.clone();
                    let flags = flags.clone();
                    let tx = self.tx.clone();
                    let id = id.clone();
                    let _ = call.AnswerRequested(&TypedEventHandler::<VoipPhoneCall, CallAnswerEventArgs>::new(
                        move |_: Ref<VoipPhoneCall>, args: Ref<CallAnswerEventArgs>| {
                            let accepted = args.as_ref().and_then(|a| a.AcceptedMedia().ok()).unwrap_or(VoipPhoneCallMedia::Audio);
                            let with_video = send_video && accepted.contains(VoipPhoneCallMedia::Video);
                            if !flags.answered.swap(true, Ordering::SeqCst) {
                                let _ = tx.send(Command::Answer { id: id.clone(), video: with_video });
                            }
                            if !flags.active.load(Ordering::SeqCst) {
                                match handler_call.NotifyCallActive() {
                                    Ok(()) => flags.active.store(true, Ordering::SeqCst),
                                    Err(error) => log_call("marking the call active", error),
                                }
                            }
                            Ok(())
                        },
                    ));
                }
                // Declined from Windows' call UI or a headset.
                {
                    let handler_call = call.clone();
                    let flags = flags.clone();
                    let tx = self.tx.clone();
                    let id = id.clone();
                    let _ = call.RejectRequested(&TypedEventHandler::<VoipPhoneCall, CallRejectEventArgs>::new(
                        move |_: Ref<VoipPhoneCall>, _: Ref<CallRejectEventArgs>| {
                            if !flags.answered.load(Ordering::SeqCst) && !flags.ended.swap(true, Ordering::SeqCst) {
                                let _ = handler_call.NotifyCallEnded();
                                flags.active.store(false, Ordering::SeqCst);
                                let _ = tx.send(Command::Decline { id: id.clone() });
                            }
                            Ok(())
                        },
                    ));
                }
            }

            if let Ok(mut shared) = self.shared.lock() {
                *shared = Some(Shared { id, flags: flags.clone() });
            }
            self.current = Some(Active { call, info: s.clone(), flags, accepted_notified: false, start_time_set: false });
        }

        fn advance(coordinator: Option<&VoipCallCoordinator>, active: &mut Active, s: CallSnapshot) {
            let old_muted = active.flags.muted.swap(s.muted, Ordering::SeqCst);
            if old_muted != s.muted && let Some(coordinator) = coordinator {
                let result = if s.muted { coordinator.NotifyMuted() } else { coordinator.NotifyUnmuted() };
                if let Err(error) = result { log_call("notifying Windows of mute", error); }
            }
            let incoming = s.direction == CallDirection::Incoming;
            if incoming && s.phase != CallPhase::Ringing && !active.accepted_notified {
                if !active.flags.answered.swap(true, Ordering::SeqCst) {
                    // Answered in whats-rs (or from its Windows notification): tell Windows
                    // the incoming call was accepted. Windows then raises AnswerRequested,
                    // whose handler marks the call active.
                    match active.call.NotifyCallAccepted(media_for(&s, s.video_on)) {
                        Ok(()) => active.accepted_notified = true,
                        Err(error) => {
                            active.flags.answered.store(false, Ordering::SeqCst);
                            log_call("accepting the call in Windows", error);
                        }
                    }
                } else {
                    // The system already accepted it (AnswerRequested/headset).
                    active.accepted_notified = true;
                }
            }
            if s.phase == CallPhase::Active && !active.flags.active.load(Ordering::SeqCst) {
                match active.call.NotifyCallActive() {
                    Ok(()) => { active.flags.active.store(true, Ordering::SeqCst); }
                    Err(error) => log_call("marking the call active", error),
                }
            }
            if s.phase == CallPhase::Active && !active.start_time_set {
                let since = s.since.unwrap_or_else(|| std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs() as i64));
                let _ = active.call.SetStartTime(DateTime { UniversalTime: (since + 11_644_473_600) * 10_000_000 });
                active.start_time_set = true;
            }
            active.info = s;
        }

        fn hide_notice(&mut self) {
            let Some(notice) = self.notice.take() else { return; };
            let _ = notice.notifier.Hide(&notice.notification);
            if let Ok(history) = ToastNotificationManager::History() {
                let _ = history.RemoveGroupedTagWithId(&HSTRING::from(TOAST_TAG), &HSTRING::from(TOAST_GROUP), &HSTRING::from(APP_ID));
            }
        }

        fn end_current(&mut self) {
            let Some(active) = self.current.take() else {
                if let Ok(mut shared) = self.shared.lock() { *shared = None; }
                return;
            };
            if !active.flags.ended.swap(true, Ordering::SeqCst) {
                if let Err(error) = active.call.NotifyCallEnded() { log_call("ending the call in Windows", error); }
            }
            active.flags.active.store(false, Ordering::SeqCst);
            if let Ok(mut shared) = self.shared.lock() { *shared = None; }
        }

        fn finish(&mut self) {
            self.hide_notice();
            self.end_current();
        }

        fn show_notice(&mut self, s: &CallSnapshot) {
            if self.notice.is_some() { return; }
            let image = toast_image(s);
            let xml = XmlDocument::new().and_then(|doc| {
                doc.LoadXml(&HSTRING::from(toast_xml(s, image.as_deref())))?;
                Ok(doc)
            });
            let doc = match xml {
                Ok(doc) => doc,
                Err(error) => { log_call("building the incoming call notification", error); return; }
            };
            let notification = match ToastNotification::CreateToastNotification(&doc) {
                Ok(notification) => notification,
                Err(error) => { log_call("creating the incoming call notification", error); return; }
            };
            let _ = notification.SetTag(&HSTRING::from(TOAST_TAG));
            let _ = notification.SetGroup(&HSTRING::from(TOAST_GROUP));
            let tx = self.tx.clone();
            let _ = notification.Activated(&TypedEventHandler::<ToastNotification, IInspectable>::new(
                move |_: Ref<ToastNotification>, args: Ref<IInspectable>| {
                    let arguments = args.as_ref()
                        .and_then(|a| a.cast::<ToastActivatedEventArgs>().ok())
                        .and_then(|a| a.Arguments().ok())
                        .map(|a| a.to_string())
                        .unwrap_or_default();
                    if let Some(command) = toast_command(&arguments) { let _ = tx.send(command); }
                    Ok(())
                },
            ));
            let notifier = match ToastNotificationManager::CreateToastNotifierWithId(&HSTRING::from(APP_ID)) {
                Ok(notifier) => notifier,
                Err(error) => { log_call("opening the notification channel", error); return; }
            };
            if notifier.Setting().is_ok_and(|setting| setting.0 != 0) {
                crate::platform::log_call("incoming call notification", &"notifications are turned off for whats-rs");
                return;
            }
            match notifier.Show(&notification) {
                Ok(()) => self.notice = Some(Notice { id: s.id.clone(), notifier, notification }),
                Err(error) => log_call("showing the incoming call notification", error),
            }
        }
    }

    impl Drop for Inner {
        fn drop(&mut self) {
            if self.disabled { return; }
            self.finish();
            self.shown = None;
            self.refresh_taskbar();
            if let Some(taskbar) = self.taskbar.as_mut()
                && let Some(icon) = taskbar.overlay.take()
            {
                unsafe { let _ = DestroyIcon(icon); }
            }
        }
    }
}

#[cfg(windows)]
fn log_call(what: &str, why: &str) {
    use std::io::Write;
    if let Ok(mut log) = std::fs::OpenOptions::new().create(true).append(true).open(data_dir().join("calls.log")) {
        let _ = writeln!(log, "{what}: {why}");
    }
}

/// A small square JPEG of `source`, safe to show as a toast's circular picture.
/// Windows rejects some formats and any path URI that is not properly escaped.
#[cfg(windows)]
fn notification_photo(source: &Path) -> Option<PathBuf> {
    use std::hash::{Hash, Hasher};
    if !source.is_file() { return None; }
    let meta = std::fs::metadata(source).ok()?;
    if meta.len() == 0 || meta.len() > 12 * 1024 * 1024 { return None; }
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    source.to_string_lossy().hash(&mut hasher);
    meta.modified().ok().and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok()).map(|d| d.as_secs()).hash(&mut hasher);
    let dir = data_dir().join("toast-images");
    std::fs::create_dir_all(&dir).ok()?;
    let out = dir.join(format!("{:016x}.jpg", hasher.finish()));
    if std::fs::metadata(&out).is_ok_and(|m| m.len() > 0) { return Some(out); }
    let mut reader = ::image::ImageReader::open(source).ok()?.with_guessed_format().ok()?;
    let mut limits = ::image::Limits::default();
    limits.max_image_width = Some(4096);
    limits.max_image_height = Some(4096);
    limits.max_alloc = Some(128 * 1024 * 1024);
    reader.limits(limits);
    let image = reader.decode().ok()?;
    let side = image.width().min(image.height());
    if side == 0 { return None; }
    let square = image
        .crop_imm((image.width() - side) / 2, (image.height() - side) / 2, side, side)
        .resize_exact(128, 128, ::image::imageops::FilterType::Triangle)
        .into_rgb8();
    let mut file = std::fs::File::create(&out).ok()?;
    let mut encoder = ::image::codecs::jpeg::JpegEncoder::new_with_quality(&mut file, 86);
    encoder.encode_image(&square).ok()?;
    Some(out)
}

/// Toast XML for a message, with the sender's picture as a round app logo override.
#[cfg(windows)]
fn message_toast_xml(title: &str, body: &str, sound: bool, image: Option<&Path>) -> String {
    let picture = image.map_or_else(String::new, |p| {
        format!(r#"<image placement="appLogoOverride" hint-crop="circle" src="{}"/>"#, win::xml_escape(&win::file_uri(p)))
    });
    let audio = if sound {
        r#"<audio src="ms-winsoundevent:Notification.Default" loop="false"/>"#
    } else {
        r#"<audio silent="true"/>"#
    };
    format!(
        r#"<toast><visual><binding template="ToastGeneric"><text>{}</text><text>{}</text>{picture}</binding></visual>{audio}</toast>"#,
        win::xml_escape(title),
        win::xml_escape(body),
    )
}

#[cfg(windows)]
fn show_message_toast(title: &str, body: &str, sound: bool, photo: Option<PathBuf>) {
    use windows::Data::Xml::Dom::XmlDocument;
    use windows::UI::Notifications::{ToastNotification, ToastNotificationManager};
    use windows::core::HSTRING;
    let photo = photo.and_then(|p| notification_photo(&p)).or_else(brand_icon);
    let doc = XmlDocument::new().and_then(|doc| {
        doc.LoadXml(&HSTRING::from(message_toast_xml(title, body, sound, photo.as_deref())))?;
        Ok(doc)
    });
    let Ok(doc) = doc else { return; };
    let Ok(toast) = ToastNotification::CreateToastNotification(&doc) else { return; };
    let Ok(notifier) = ToastNotificationManager::CreateToastNotifierWithId(&HSTRING::from(APP_ID)) else { return; };
    let _ = notifier.Show(&toast);
}

/// `photo` is shown round beside the words, where the system can.
pub fn notify(title: String, body: String, sound: bool, photo: Option<PathBuf>) {
    let body: String = body.chars().take(200).collect();
    std::thread::spawn(move || {
        #[cfg(windows)]
        show_message_toast(&title, &body, sound, photo);
        #[cfg(not(windows))]
        let _ = sound;
        #[cfg(target_os = "linux")]
        {
            let mut cmd = std::process::Command::new("notify-send");
            cmd.args(["--app-name=WhatsApp", "--category=im.received"]);
            if let Some(icon) = photo.as_deref().filter(|p| p.is_file()) {
                cmd.arg("--icon").arg(icon);
            } else {
                cmd.args(["--icon", "whatsapp"]);
            }
            let _ = cmd.args(["--", &title, &body]).status();
        }
        #[cfg(target_os = "macos")]
        let _ = std::process::Command::new("osascript")
            .args(["-e", "on run argv", "-e", "display notification (item 2 of argv) with title (item 1 of argv)", "-e", "end run", "--", &title, &body])
            .status();
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn received_programs_are_never_run() {
        for bad in ["a.exe", "a.bat", "a.js", "a.lnk", "a.pdf.exe", "a", "a.docm", "a.html", "a.scr", "a.svg"] {
            assert!(!harmless(Path::new(bad)), "{bad}");
        }
        assert!(harmless(Path::new("a.PDF")));
    }

    #[cfg(windows)]
    fn sample_call() -> CallSnapshot {
        CallSnapshot {
            id: "C1".into(),
            direction: CallDirection::Incoming,
            phase: CallPhase::Ringing,
            video: false,
            video_on: false,
            muted: false,
            since: None,
            name: "Meera & <Co>".into(),
            number: "+91 98000 00001".into(),
            image: None,
            group: false,
        }
    }

    #[cfg(windows)]
    #[test]
    fn notification_photos_become_clean_file_uris() {
        let uri = super::win::file_uri(Path::new(r"C:\Users\Me\My Photos\a b.jpg"));
        assert_eq!(uri, "file:///C:/Users/Me/My%20Photos/a%20b.jpg");
        assert_eq!(super::win::file_uri(Path::new(r"\\?\UNC\server\share\a b.jpg")), "file://server/share/a%20b.jpg");
        let xml = message_toast_xml("Meera & <Co>", "Hello <you>", true, Some(Path::new(r"C:\Users\Me\My Photos\a b.jpg")));
        assert!(xml.contains(r#"<image placement="appLogoOverride" hint-crop="circle" src="file:///C:/Users/Me/My%20Photos/a%20b.jpg"/>"#), "{xml}");
        assert!(xml.contains("<text>Meera &amp; &lt;Co&gt;</text>") && xml.contains("<text>Hello &lt;you&gt;</text>"), "{xml}");
        assert!(xml.contains("ms-winsoundevent:Notification.Default") && !xml.contains("silent"));
        let quiet = message_toast_xml("Meera", "Hi", false, None);
        assert!(quiet.contains(r#"<audio silent="true"/>"#) && !quiet.contains("<image"), "{quiet}");
    }

    #[cfg(windows)]
    #[test]
    fn incoming_call_toast_has_accept_and_decline_actions() {
        let call = sample_call();
        let xml = super::win::toast_xml(&call, None);
        assert!(xml.starts_with(r#"<toast scenario="incomingCall""#), "{xml}");
        assert!(xml.contains("Meera &amp; &lt;Co&gt;") && xml.contains("Incoming voice call · +91 98000 00001"), "{xml}");
        assert!(xml.contains(r#"content="Decline" arguments="decline|C1""#), "{xml}");
        assert!(xml.contains(r#"content="Accept" arguments="accept-voice|C1""#), "{xml}");
        let mut video = call.clone();
        video.video = true;
        video.name = "Meera".into();
        let xml = super::win::toast_xml(&video, Some(Path::new(r"C:\a\b.jpg")));
        assert!(xml.contains("Incoming video call · +91 98000 00001") && xml.contains("accept-video|C1"), "{xml}");
        assert!(xml.contains(r#"src="file:///C:/a/b.jpg""#), "{xml}");
        assert!(matches!(super::win::toast_command("decline|C1"), Some(Command::Decline { id }) if id == "C1"));
        assert!(matches!(super::win::toast_command("accept-video|C1"), Some(Command::Answer { id, video: true }) if id == "C1"));
        assert!(matches!(super::win::toast_command("accept-voice|C1"), Some(Command::Answer { id, video: false }) if id == "C1"));
        assert!(super::win::toast_command("open|C1").is_none());
        assert!(super::win::toast_command("decline|").is_none());
    }

    #[cfg(windows)]
    #[test]
    fn the_taskbar_call_badge_is_a_valid_windows_icon() {
        let icon = super::win::overlay_icon().expect("call-overlay.ico loads as an HICON");
        assert!(!icon.0.is_null());
        unsafe { let _ = windows::Win32::UI::WindowsAndMessaging::DestroyIcon(icon); }
    }
}
