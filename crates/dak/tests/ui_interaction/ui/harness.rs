//! Deterministic, windowless harness for the real Dak view and update logic.
//!
//! The production `ui` module is included by the surrounding shim, so this
//! harness lays out and drives the real iced widget tree: the same view,
//! buttons, menus, text editor and scrollable. It does not open a window, move
//! the mouse, touch the user's profile, or talk to a real bridge.
//!
//! Widgets are found by their visible text where possible (through iced's
//! `Operation::text`), so clicks are derived from the actual layout instead of
//! hard-coded screen coordinates. Global subscription messages (Escape and
//! Ctrl+K) and engine updates are fed into `App::update` directly.
//!
//! iced's runtime applies `Task`s returned by `App::update` (scroll-to, focus,
//! select-all, window close). `iced_runtime` is not a direct dependency of this
//! test, so [`Harness::apply`] reproduces those few widget operations from the
//! returned task's unit count and the state transition. Everything else goes
//! through the real widget event handlers.

use super::super::*;
use super::THREAD;
use crate::protocol::{Chat, Contact, Event as BridgeEvent, Message as BridgeMessage, Origin};
use iced::advanced::graphics::text::font_system;
use iced::advanced::widget::operation::scrollable::{AbsoluteOffset, Scrollable};
use iced::advanced::widget::operation::{Focusable, TextInput};
use iced::advanced::widget::{Id, Operation, Tree};
use iced::advanced::{layout, Clipboard, Layout, Shell, Widget};
use iced::keyboard::key::{self, Named};
use iced::{keyboard, mouse, window, Event, Font, Pixels, Point, Rectangle, Size, Vector};
use std::borrow::Cow;
use std::cell::RefCell;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::Once;
use std::time::Duration;
use tokio::sync::mpsc::{unbounded_channel, UnboundedReceiver, UnboundedSender};

pub const ME: &str = "919800000000@s.whatsapp.net";
pub const SHORT_ID: &str = "919800000001@s.whatsapp.net";
pub const LONG_ID: &str = "919800000002@s.whatsapp.net";
pub const UNREAD_ID: &str = "919800000003@s.whatsapp.net";
pub const SHORT_NAME: &str = "Aarav Short";
pub const LONG_NAME: &str = "Meera Long";
pub const UNREAD_NAME: &str = "Kiran Unread";
pub const SHORT_TOTAL: usize = 4;
pub const LONG_TOTAL: usize = 180;
/// Mirrors `PAGE` in `ui/mod.rs`; kept here so assertions read clearly.
pub const PAGE: usize = 60;

const WINDOW_W: f32 = 1180.0;
const WINDOW_H: f32 = 760.0;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Scope {
    /// The whole window.
    Window,
    /// The visible part of the chat list's scroll viewport.
    List,
    /// The visible part of the open thread's scroll viewport.
    Thread,
}

#[derive(Debug, Clone)]
pub struct TextHit {
    pub text: String,
    /// Text bounds clipped to the chosen scope, so the point is visible.
    pub bounds: Rectangle,
    /// The text widget's unclipped bounds.
    pub raw: Rectangle,
}

#[derive(Debug, Clone)]
pub struct ScrollInfo {
    pub id: Option<Id>,
    pub bounds: Rectangle,
    pub content: Rectangle,
    pub translation: Vector,
}

impl ScrollInfo {
    pub fn overflow(&self) -> Vector {
        Vector::new(
            (self.content.width - self.bounds.width).max(0.0),
            (self.content.height - self.bounds.height).max(0.0),
        )
    }
}

#[derive(Debug, Clone)]
pub struct InputInfo {
    pub id: Option<Id>,
    pub bounds: Rectangle,
    pub text: String,
    pub focused: bool,
}

#[derive(Debug, Clone)]
pub struct TextEntry {
    pub text: String,
    /// Bounds in the coordinate space of the nearest enclosing container.
    pub layout: Rectangle,
    /// Bounds after applying the enclosing scrollable's translation.
    pub screen: Rectangle,
    /// `Some(list/thread scroll id)` when this text lives inside a scrollable.
    pub scroll: Option<Option<Id>>,
}

#[derive(Debug, Default, Clone)]
pub struct Probe {
    pub texts: Vec<TextEntry>,
    pub scrollables: Vec<ScrollInfo>,
    pub inputs: Vec<InputInfo>,
    pending_scroll: Option<ScrollInfo>,
    active_scrolls: Vec<ScrollInfo>,
}

impl Probe {
    pub fn scroll(&self, id: &str) -> Option<&ScrollInfo> {
        let wanted = Id::new(static_id(id));
        self.scrollables.iter().find(|s| s.id.as_ref() == Some(&wanted))
    }

    pub fn list_scroll(&self) -> Option<&ScrollInfo> {
        // Settings pages scroll too, so the chat list is found by its id.
        self.scrollables.iter().find(|s| s.id == Some(Id::new(view::CHATS)))
    }

    pub fn input(&self, id: &str) -> Option<&InputInfo> {
        let wanted = Id::new(static_id(id));
        self.inputs.iter().find(|i| i.id.as_ref() == Some(&wanted))
    }
}

fn static_id(id: &str) -> &'static str {
    match id {
        SEARCH => SEARCH,
        COMPOSER => COMPOSER,
        view::THREAD => view::THREAD,
        other => Box::leak(other.to_owned().into_boxed_str()),
    }
}

impl Operation for Probe {
    fn traverse(&mut self, operate: &mut dyn FnMut(&mut dyn Operation)) {
        if let Some(scroll) = self.pending_scroll.take() {
            self.active_scrolls.push(scroll);
            operate(self);
            self.active_scrolls.pop();
        } else {
            operate(self);
        }
    }

    fn scrollable(
        &mut self,
        id: Option<&Id>,
        bounds: Rectangle,
        content_bounds: Rectangle,
        translation: Vector,
        _state: &mut dyn Scrollable,
    ) {
        let info = ScrollInfo {
            id: id.cloned(),
            bounds,
            content: content_bounds,
            translation,
        };
        self.pending_scroll = Some(info.clone());
        self.scrollables.push(info);
    }

    fn focusable(&mut self, _id: Option<&Id>, _bounds: Rectangle, _state: &mut dyn Focusable) {}

    fn text_input(&mut self, id: Option<&Id>, bounds: Rectangle, state: &mut dyn TextInput) {
        self.inputs.push(InputInfo {
            id: id.cloned(),
            bounds,
            text: state.text().to_owned(),
            focused: false,
        });
    }

    fn text(&mut self, _id: Option<&Id>, bounds: Rectangle, text: &str) {
        let outer = self.active_scrolls.first();
        let translation = self
            .active_scrolls
            .last()
            .map(|s| s.translation)
            .unwrap_or(Vector::ZERO);
        let screen = Rectangle {
            x: bounds.x - translation.x,
            y: bounds.y - translation.y,
            width: bounds.width,
            height: bounds.height,
        };
        self.texts.push(TextEntry {
            text: text.to_owned(),
            layout: bounds,
            screen,
            scroll: outer.map(|s| s.id.clone()),
        });
    }
}

// `FocusedProbe` gathers focus through the focusable hook (where is_focused()
// lives) and input bounds through the text_input hook.

struct FocusOp {
    target: Id,
}

impl Operation for FocusOp {
    fn traverse(&mut self, operate: &mut dyn FnMut(&mut dyn Operation)) {
        operate(self);
    }

    fn focusable(&mut self, id: Option<&Id>, _bounds: Rectangle, state: &mut dyn Focusable) {
        if id == Some(&self.target) {
            state.focus();
        } else {
            state.unfocus();
        }
    }
}

struct SelectAllOp {
    target: Id,
}

impl Operation for SelectAllOp {
    fn traverse(&mut self, operate: &mut dyn FnMut(&mut dyn Operation)) {
        operate(self);
    }

    fn text_input(&mut self, id: Option<&Id>, _bounds: Rectangle, state: &mut dyn TextInput) {
        if id == Some(&self.target) {
            state.select_all();
        }
    }
}

/// Runs the real lookup behind `Message::Jump`.
struct LocateOp(view::Locate);
impl Operation for LocateOp {
    fn traverse(&mut self, operate: &mut dyn FnMut(&mut dyn Operation)) {
        operate(self);
    }
    fn container(&mut self, id: Option<&Id>, bounds: Rectangle) {
        Operation::<f32>::container(&mut self.0, id, bounds);
    }
    fn scrollable(&mut self, id: Option<&Id>, bounds: Rectangle, content: Rectangle, by: Vector, state: &mut dyn Scrollable) {
        Operation::<f32>::scrollable(&mut self.0, id, bounds, content, by, state);
    }
}

struct ScrollToOp {
    target: Id,
    y: f32,
}

impl Operation for ScrollToOp {
    fn traverse(&mut self, operate: &mut dyn FnMut(&mut dyn Operation)) {
        operate(self);
    }

    fn scrollable(
        &mut self,
        id: Option<&Id>,
        _bounds: Rectangle,
        _content_bounds: Rectangle,
        _translation: Vector,
        state: &mut dyn Scrollable,
    ) {
        if id == Some(&self.target) {
            state.scroll_to(AbsoluteOffset { x: None, y: Some(self.y) });
        }
    }
}

struct FocusedProbe {
    target: Id,
    focused: Option<bool>,
    inputs: Vec<(Option<Id>, bool, Rectangle, String)>,
}

impl Operation for FocusedProbe {
    fn traverse(&mut self, operate: &mut dyn FnMut(&mut dyn Operation)) {
        operate(self);
    }

    fn focusable(&mut self, id: Option<&Id>, _bounds: Rectangle, state: &mut dyn Focusable) {
        if id == Some(&self.target) {
            self.focused = Some(state.is_focused());
        }
    }
}

#[derive(Default)]
struct TestClipboard {
    contents: Option<String>,
}

impl Clipboard for TestClipboard {
    fn read(&self, _kind: iced::advanced::clipboard::Kind) -> Option<String> {
        self.contents.clone()
    }

    fn write(&mut self, _kind: iced::advanced::clipboard::Kind, contents: String) {
        self.contents = Some(contents);
    }
}

#[derive(Debug, Clone)]
struct Snap {
    chat: Option<String>,
    limit: usize,
    len: usize,
    following: bool,
    settling: bool,
    hold_top: Option<f32>,
    gap: f32,
    from_top: f32,
}

impl Snap {
    fn of(app: &App) -> Self {
        match &app.thread {
            Some(t) => Self {
                chat: Some(t.chat.clone()),
                limit: t.limit,
                len: t.messages.len(),
                following: t.scroll.following,
                settling: t.scroll.settling,
                hold_top: t.scroll.hold_top,
                gap: t.gap(),
                from_top: t.scroll.from_top,
            },
            None => Self {
                chat: None,
                limit: 0,
                len: 0,
                following: false,
                settling: false,
                hold_top: None,
                gap: 0.0,
                from_top: 0.0,
            },
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct ScrollView {
    pub from_top: f32,
    pub overflow: f32,
    pub gap: f32,
    pub following: bool,
    pub show_jump: bool,
    pub settling: bool,
    pub known: bool,
}

/// The in-process test driver.
pub struct Harness {
    dir: tempfile::TempDir,
    app: App,
    commands: UnboundedReceiver<Command>,
    tree: Tree,
    renderer: iced::Renderer,
    size: Size,
    cursor: Option<Point>,
    clipboard: Rc<RefCell<TestClipboard>>,
    closed_windows: Vec<window::Id>,
    last_task_units: usize,
    log: Vec<String>,
}

static FONTS: Once = Once::new();

fn install_fonts() {
    FONTS.call_once(|| {
        let mut fonts = font_system().write().expect("font system");
        fonts.load_font(Cow::Borrowed(
            include_bytes!("../../../assets/fonts/Roboto-Regular.ttf"),
        ));
        fonts.load_font(Cow::Borrowed(
            include_bytes!("../../../assets/fonts/Roboto-Medium.ttf"),
        ));
    });
}

fn seed_store(store: &mut Store) {
    let now = engine::now();
    let base = now - 50_000;
    store.set_meta("look", "dark").expect("look");
    store.set_meta("me", ME).expect("me");
    store.set_meta("me_name", "Smoke Tester").expect("me_name");

    let mut seq = 0;
    let mut apply = |store: &mut Store, event: BridgeEvent| {
        seq += 1;
        store.apply(seq, &event, now).expect("seed event");
    };

    apply(
        store,
        BridgeEvent::Chats {
            chats: vec![
                Chat {
                    blocked: None, disappearing: None, community: None, parent: None,
                    id: SHORT_ID.into(),
                    name: None,
                    ts: Some(base + 400),
                    unread: Some(0),
                    pinned: None,
                    muted_until: None,
                    archived: None,
                },
                Chat {
                    blocked: None, disappearing: None, community: None, parent: None,
                    id: LONG_ID.into(),
                    name: None,
                    ts: Some(base + 500),
                    unread: Some(1),
                    pinned: None,
                    muted_until: None,
                    archived: None,
                },
                Chat {
                    blocked: None, disappearing: None, community: None, parent: None,
                    id: UNREAD_ID.into(),
                    name: None,
                    ts: Some(base + 450),
                    unread: Some(2),
                    pinned: None,
                    muted_until: None,
                    archived: None,
                },
            ],
        },
    );
    apply(
        store,
        BridgeEvent::Contacts {
            contacts: vec![
                Contact { id: SHORT_ID.into(), name: Some(SHORT_NAME.into()), notify: None },
                Contact { id: LONG_ID.into(), name: Some(LONG_NAME.into()), notify: None },
                Contact { id: UNREAD_ID.into(), name: Some(UNREAD_NAME.into()), notify: None },
            ],
        },
    );

    let mut messages = Vec::new();
    for i in 1..=SHORT_TOTAL {
        let from_me = i % 3 == 0;
        messages.push(BridgeMessage {
            forwarded: None, album: None, thumb: None, link: None, mentions: None,
            id: format!("short-{i:03}"),
            chat: SHORT_ID.into(),
            sender: Some(if from_me { ME } else { SHORT_ID }.into()),
            sender_name: Some(if from_me { "Smoke Tester" } else { SHORT_NAME }.into()),
            from_me,
            ts: base + 100 + i as i64,
            kind: "text".into(),
            text: format!("short message {i}"),
            status: if from_me { 3 } else { 3 },
            quote: None,
            media: None,
        });
    }
    for i in 1..=LONG_TOTAL {
        let from_me = i % 4 == 0;
        // A few taller messages make the thread height irregular, like real
        // history, without hiding the unique marker texts used by tests.
        let text = if i % 17 == 0 {
            format!(
                "long message {i:03} — this is a deliberately longer line so the bubble wraps across more than one line in the thread."
            )
        } else if i % 29 == 0 {
            format!("long message {i:03}\n(a second line)")
        } else {
            format!("long message {i:03}")
        };
        messages.push(BridgeMessage {
            forwarded: None, album: None, thumb: None, link: None, mentions: None,
            id: format!("long-{i:03}"),
            chat: LONG_ID.into(),
            sender: Some(if from_me { ME } else { LONG_ID }.into()),
            sender_name: Some(if from_me { "Smoke Tester" } else { LONG_NAME }.into()),
            from_me,
            ts: base + 600 + i as i64,
            kind: "text".into(),
            text,
            status: if from_me { 3 } else { 3 },
            quote: None,
            media: None,
        });
    }
    for i in 1..=3 {
        messages.push(BridgeMessage {
            forwarded: None, album: None, thumb: None, link: None, mentions: None,
            id: format!("unread-{i:03}"),
            chat: UNREAD_ID.into(),
            sender: Some(UNREAD_ID.into()),
            sender_name: Some(UNREAD_NAME.into()),
            from_me: false,
            ts: base + 460 + i as i64,
            kind: "text".into(),
            text: format!("unread message {i}"),
            status: 3,
            quote: None,
            media: None,
        });
    }
    apply(store, BridgeEvent::Messages { messages, origin: Origin::History });
}

impl Harness {
    /// Creates a linked, offline profile with short, long and unread chats.
    pub fn new() -> Self {
        Self::with_size(WINDOW_W, WINDOW_H)
    }

    pub fn with_size(width: f32, height: f32) -> Self {
        install_fonts();
        let dir = tempfile::tempdir().expect("temp profile");
        let db = dir.path().join("dak.db");
        let mut store = Store::open(&db).expect("open store");
        seed_store(&mut store);
        let (commands_tx, commands) = unbounded_channel();
        let app = App::new(store, commands_tx);
        let renderer = iced::Renderer::new(Font::with_name("Roboto"), Pixels(16.0));
        let mut harness = Self {
            dir,
            app,
            commands,
            tree: Tree::empty(),
            renderer,
            size: Size::new(width, height),
            cursor: None,
            clipboard: Rc::new(RefCell::new(TestClipboard::default())),
            closed_windows: Vec::new(),
            last_task_units: 0,
            log: Vec::new(),
        };
        // A linked profile whose fake bridge is currently offline.
        harness.system(Message::Engine(Update::Link { state: Link::Offline, qr: None }));
        harness
    }

    pub fn app_store_contact(&mut self, id: &str, name: &str) {
        let e = serde_json::from_str(&format!(r##"{{"event":"contacts","contacts":[{{"id":"{id}","name":"{name}"}}]}}"##)).unwrap();
        self.app.store.apply(900_000, &e, 0).unwrap();
    }

    pub fn app_event(&mut self, event: &crate::protocol::Event) { self.app.store.apply(900_001, event, 0).unwrap(); }

    pub fn app_photo(&mut self, id: &str, path: &str) {
        self.app.avatars.known.insert(id.into(), path.into());
    }

    /// Without running what follows from it, such as waiting.
    pub fn only(&mut self, m: Message) { drop(self.app.update(m)); }

    pub fn forget_photos(&mut self) { self.app.avatars.clear(); }

    pub fn data_dir(&self) -> &std::path::Path {
        self.dir.path()
    }

    pub fn app(&self) -> &App {
        &self.app
    }

    pub fn title(&self) -> String {
        self.app.title()
    }

    // ---- reading presentation state ---------------------------------------

    pub fn probe(&mut self) -> Probe {
        let mut probe = Probe::default();
        self.operate(&mut probe);
        probe
    }

    pub fn focused(&mut self, id: &str) -> bool {
        let mut op = FocusedProbe {
            target: Id::new(static_id(id)),
            focused: None,
            inputs: Vec::new(),
        };
        self.operate(&mut op);
        op.focused.unwrap_or(false)
    }

    pub fn input_text(&mut self, id: &str) -> String {
        self.probe()
            .input(id)
            .map(|i| i.text.clone())
            .unwrap_or_else(|| panic!("no text input {id}"))
    }

    pub fn composer_text(&self) -> String {
        // The composer is an iced `text_editor`; it exposes focus via
        // Operation::focusable but does not report its text to Operation.
        // `App::draft` is the same content the editor renders.
        self.app.draft.text()
    }

    pub fn thread_scroll(&self) -> Option<ScrollView> {
        let t = self.app.thread.as_ref()?;
        Some(ScrollView {
            from_top: t.scroll.from_top,
            overflow: t.scroll.overflow,
            gap: t.gap(),
            following: t.scroll.following,
            show_jump: t.show_jump,
            settling: t.scroll.settling,
            known: t.scroll.known,
        })
    }

    pub fn thread_scrollable(&mut self) -> ScrollInfo {
        self.probe()
            .scroll(view::THREAD)
            .cloned()
            .expect("thread scrollable is mounted")
    }

    pub fn list_scrollable(&mut self) -> ScrollInfo {
        self.probe()
            .list_scroll()
            .cloned()
            .expect("list scrollable is mounted")
    }

    pub fn thread_chat(&self) -> Option<&str> {
        self.app.thread.as_ref().map(|t| t.chat.as_str())
    }

    pub fn thread_len(&self) -> usize {
        self.app.thread.as_ref().map_or(0, |t| t.messages.len())
    }

    pub fn thread_limit(&self) -> usize {
        self.app.thread.as_ref().map_or(0, |t| t.limit)
    }

    pub fn thread_first(&self) -> Option<&str> {
        self.app
            .thread
            .as_ref()
            .and_then(|t| t.messages.first())
            .map(|m| m.text.as_str())
    }

    pub fn thread_last_message(&self) -> Option<&str> {
        self.app
            .thread
            .as_ref()
            .and_then(|t| t.messages.last())
            .map(|m| m.text.as_str())
    }

    pub fn has_reply(&self) -> bool {
        self.app.thread.as_ref().is_some_and(|t| t.reply.is_some())
    }

    pub fn take_commands(&mut self) -> Vec<Command> {
        let mut out = Vec::new();
        while let Ok(command) = self.commands.try_recv() {
            out.push(command);
        }
        out
    }

    pub fn closed_windows(&self) -> &[window::Id] {
        &self.closed_windows
    }

    // ---- locating things from the laid-out tree ---------------------------

    fn clip(&mut self, scope: Scope) -> Rectangle {
        match scope {
            Scope::Window => Rectangle::with_size(self.size),
            Scope::List => self.list_scrollable().bounds,
            Scope::Thread => self.thread_scrollable().bounds,
        }
    }

    fn in_scope(scope: Scope, entry: &TextEntry) -> bool {
        match scope {
            Scope::Window => true,
            Scope::List => entry.scroll.as_ref().is_some_and(|s| s.as_ref() == Some(&Id::new(view::CHATS))),
            Scope::Thread => entry
                .scroll
                .as_ref()
                .is_some_and(|s| s.as_ref() == Some(&Id::new(view::THREAD))),
        }
    }

    /// All visible occurrences of an exact text label within a scope.
    pub fn hits(&mut self, label: &str, scope: Scope) -> Vec<TextHit> {
        let clip = self.clip(scope);
        let window = Rectangle::with_size(self.size);
        self.probe()
            .texts
            .into_iter()
            .filter(|entry| entry.text == label && Self::in_scope(scope, entry))
            .filter_map(|entry| {
                let bounds = entry.screen.intersection(&clip)?.intersection(&window)?;
                (bounds.width > 0.5 && bounds.height > 0.5).then_some(TextHit {
                    text: entry.text,
                    bounds,
                    raw: entry.screen,
                })
            })
            .collect()
    }

    pub fn has_text(&mut self, label: &str, scope: Scope) -> bool {
        !self.hits(label, scope).is_empty()
    }

    /// The one visible occurrence of a label, with a useful failure message.
    pub fn hit(&mut self, label: &str, scope: Scope) -> TextHit {
        let hits = self.hits(label, scope);
        if hits.len() == 1 {
            return hits.into_iter().next().unwrap();
        }
        let visible = self.visible_texts(scope);
        panic!(
            "expected one visible {label:?} in {scope:?}, found {}; visible in scope: {visible:?}",
            hits.len()
        );
    }

    pub fn hit_any(&mut self, label: &str, scope: Scope) -> TextHit {
        let mut hits = self.hits(label, scope);
        if hits.is_empty() {
            let visible = self.visible_texts(scope);
            panic!("no visible {label:?} in {scope:?}; visible in scope: {visible:?}");
        }
        hits.remove(0)
    }

    pub fn visible_texts(&mut self, scope: Scope) -> Vec<String> {
        let clip = self.clip(scope);
        self.probe()
            .texts
            .into_iter()
            .filter(|entry| Self::in_scope(scope, entry))
            .filter_map(|entry| {
                let b = entry.screen.intersection(&clip)?;
                (b.width > 0.5 && b.height > 0.5).then_some(entry.text)
            })
            .collect()
    }

    /// All laid-out text labels, including clipped ones (debugging aid).
    pub fn all_texts(&mut self) -> Vec<String> {
        self.probe().texts.into_iter().map(|entry| entry.text).collect()
    }

    // ---- iced layout / event plumbing -------------------------------------

    fn operate(&mut self, operation: &mut dyn Operation) {
        let app = &self.app;
        let mut element = view::view(app);
        self.tree.diff(element.as_widget());
        let node = element.as_widget_mut().layout(
            &mut self.tree,
            &self.renderer,
            &layout::Limits::new(Size::ZERO, self.size),
        );
        element
            .as_widget_mut()
            .operate(&mut self.tree, Layout::new(&node), &self.renderer, operation);
    }

    fn dispatch_raw(&mut self, event: &Event, cursor: mouse::Cursor) -> Vec<Message> {
        let mut messages = Vec::new();
        let size = self.size;
        let clipboard = Rc::clone(&self.clipboard);
        {
            let app = &self.app;
            let mut element = view::view(app);
            self.tree.diff(element.as_widget());
            let node = element.as_widget_mut().layout(
                &mut self.tree,
                &self.renderer,
                &layout::Limits::new(Size::ZERO, size),
            );
            let mut shell = Shell::new(&mut messages);
            let viewport = Rectangle::with_size(size);
            let mut clipboard = clipboard.borrow_mut();
            element.as_widget_mut().update(
                &mut self.tree,
                event,
                Layout::new(&node),
                cursor,
                &self.renderer,
                &mut *clipboard,
                &mut shell,
                &viewport,
            );
        }
        messages
    }

    fn dispatch(&mut self, event: Event) {
        let cursor = self.cursor.map(mouse::Cursor::Available).unwrap_or_default();
        let messages = self.dispatch_raw(&event, cursor);
        self.feed(messages);
        self.finish();
    }

    pub fn redraw(&mut self) {
        self.finish();
    }

    /// Feed a global subscription / engine message (not tied to a widget).
    pub fn system(&mut self, message: Message) {
        self.feed(vec![message]);
        self.finish();
    }

    fn feed(&mut self, messages: Vec<Message>) {
        for message in messages {
            self.apply(message);
        }
    }

    /// Process redraw requests until the scrollables have reported and no more
    /// messages are pending. This is where iced's `on_scroll` callbacks fire.
    fn finish(&mut self) {
        for _ in 0..64 {
            let event = Event::Window(window::Event::RedrawRequested(iced::time::Instant::now()));
            let cursor = self.cursor.map(mouse::Cursor::Available).unwrap_or_default();
            let messages = self.dispatch_raw(&event, cursor);
            if std::env::var_os("DAK_HARNESS_DEBUG").is_some() && !messages.is_empty() {
                eprintln!("redraw -> {:?}", messages);
            }
            if messages.is_empty() {
                return;
            }
            self.feed(messages);
        }
        panic!("UI did not settle after 64 redraws");
    }

    fn apply(&mut self, message: Message) {
        let is_open = matches!(message, Message::Open(_));
        let is_scrolled = matches!(message, Message::ThreadScrolled { .. });
        let is_jump = matches!(message, Message::JumpLatest);
        let is_submit = matches!(message, Message::Submit);
        let is_attached = matches!(message, Message::Attached(Some(_)));
        let is_reply = matches!(message, Message::Reply(_));
        let is_find = matches!(message, Message::Menu(Some(Menu::Find)));
        let jump_to = match &message { Message::Jump(id) => Some(id.clone()), _ => None };
        let is_search_key = matches!(message, Message::Key(Shortcut::Search));
        let close_window = match &message {
            Message::CloseWindow(id) => Some(*id),
            _ => None,
        };
        // `Message::Copy` returns a clipboard Task. Reproduce its one effect so
        // the test can verify the real menu item produced the right text.
        let copy_text = match &message {
            Message::Copy(id) => self.app.message(id).map(|m| m.text.clone()),
            _ => None,
        };
        let before = Snap::of(&self.app);
        let debug = std::env::var_os("DAK_HARNESS_DEBUG").is_some();
        let task = self.app.update(message);
        let units = task.units();
        if debug {
            eprintln!("apply -> units={units} before={before:?} after={:?}", Snap::of(&self.app));
        }
        self.last_task_units = units;

        if let Some(id) = close_window {
            self.closed_windows.push(id);
            return;
        }
        if let Some(text) = copy_text {
            self.clipboard.borrow_mut().contents = Some(text);
        }

        // Reproduce the widget operations that the returned Task asks iced to
        // run. The guards use `units > 0`, so a missing Task is still visible as
        // a state/scroll mismatch.
        let after = Snap::of(&self.app);
        let mut scroll_to: Option<f32> = None;
        let mut focus: Option<Id> = None;
        let mut select_all: Option<Id> = None;

        if let Some(t) = &self.app.thread {
            if units > 0 {
                if t.scroll.settling
                    && (is_open
                        || is_jump
                        || is_submit
                        || is_attached
                        || !before.settling
                        || before.chat != after.chat)
                {
                    // A `latest()` task: absolute offset 0 under Anchor::End.
                    scroll_to = Some(0.0);
                } else if is_scrolled {
                    let target = if after.limit != before.limit || before.chat != after.chat {
                        // Pagination reloaded the thread; load_thread returned
                        // Latest (following) or Offset(gap) (reading).
                        if after.following { 0.0 } else { after.gap }
                    } else if before.settling && !after.settling {
                        // The first report from far above was stale; scrolled()
                        // asked for one correction to the newest message.
                        0.0
                    } else if before.hold_top.is_some() && after.hold_top.is_none() {
                        // New content arrived below a reader; restore the top
                        // edge that absorb() remembered.
                        after.gap
                    } else if after.following {
                        0.0
                    } else {
                        after.gap
                    };
                    scroll_to = Some(target);
                }
            }

            if is_open && units > 0 {
                focus = Some(Id::new(COMPOSER));
            } else if is_reply && units > 0 {
                focus = Some(Id::new(COMPOSER));
            } else if is_submit && units > 0 {
                focus = Some(Id::new(COMPOSER));
            } else if is_search_key && units > 0 {
                focus = Some(Id::new(SEARCH));
                select_all = Some(Id::new(SEARCH));
            }
        } else if is_search_key && units > 0 {
            focus = Some(Id::new(SEARCH));
            select_all = Some(Id::new(SEARCH));
        }

        if is_find {
            focus = Some(Id::new(super::super::FIND));
        }
        if let Some(id) = jump_to {
            let mut op = LocateOp(view::Locate::new(&id));
            self.operate(&mut op);
            eprintln!("DBG {:?}", Operation::<f32>::finish(&op.0));
            if let iced::advanced::widget::operation::Outcome::Some(y) = Operation::<f32>::finish(&op.0) {
                scroll_to = Some(y);
            }
        }
        if let Some(target) = focus {
            let mut op = FocusOp { target };
            self.operate(&mut op);
        }
        if let Some(target) = select_all {
            let mut op = SelectAllOp { target };
            self.operate(&mut op);
        }
        if let Some(y) = scroll_to {
            let mut op = ScrollToOp { target: Id::new(view::THREAD), y };
            self.operate(&mut op);
        }
    }

    // ---- mouse / keyboard --------------------------------------------------

    pub fn move_to(&mut self, point: Point) {
        self.cursor = Some(point);
        self.dispatch(Event::Mouse(mouse::Event::CursorMoved { position: point }));
    }

    pub fn button(&mut self, button: mouse::Button, pressed: bool, point: Point) {
        self.cursor = Some(point);
        let event = if pressed {
            mouse::Event::ButtonPressed(button)
        } else {
            mouse::Event::ButtonReleased(button)
        };
        self.dispatch(Event::Mouse(event));
    }

    pub fn click(&mut self, point: Point) {
        self.move_to(point);
        self.button(mouse::Button::Left, true, point);
        self.button(mouse::Button::Left, false, point);
    }

    pub fn right_click(&mut self, point: Point) {
        self.move_to(point);
        self.button(mouse::Button::Right, true, point);
        self.button(mouse::Button::Right, false, point);
    }

    fn text_point(hit: &TextHit, left_aligned: bool) -> Point {
        let b = hit.bounds;
        let x = if left_aligned {
            b.x + (b.width * 0.25).clamp(4.0, 28.0)
        } else {
            b.x + b.width * 0.5
        };
        Point::new(x, b.y + b.height * 0.5)
    }

    /// Left-click a visible label. With `Scope::List` the point is biased to the
    /// left side of the label so it lands on the row body, not on its hover
    /// chevron.
    pub fn click_text(&mut self, label: &str, scope: Scope) {
        let hit = self.hit(label, scope);
        let point = Self::text_point(&hit, scope == Scope::List);
        self.click(point);
    }

    pub fn double_click_from_text(&mut self, label: &str, by: f32) {
        let hit = self.hit(label, Scope::Thread);
        let at = Point::new(hit.bounds.center_x() + by, hit.bounds.center_y());
        self.click(at);
        self.click(at);
    }

    /// Whichever side of the bubble is empty, clear of its reaction button.
    fn beside(&mut self, label: &str) -> Point {
        let hit = self.hit(label, Scope::Thread);
        let middle = (super::RAIL_W + super::LIST_W + self.size.width) / 2.0;
        let by = if hit.bounds.center_x() < middle { 250.0 } else { -250.0 };
        Point::new(hit.bounds.center_x() + by, hit.bounds.center_y())
    }

    pub fn click_beside(&mut self, label: &str) {
        let at = self.beside(label);
        self.click(at);
        // Too far apart to count as one double-click with what follows.
        self.click(Point::new(at.x + 60.0, at.y));
    }

    pub fn double_click_beside(&mut self, label: &str) {
        let at = self.beside(label);
        self.click(at);
        self.click(at);
    }

    /// Right-click a visible label, which opens chat/message menus through the
    /// real `mouse_area` handlers.
    pub fn right_click_text(&mut self, label: &str, scope: Scope) {
        let hit = self.hit(label, scope);
        let point = Self::text_point(&hit, false);
        self.right_click(point);
    }

    /// A point inside the avatar area of a chat row, derived from that row's
    /// visible name bounds. Used to check click-through under a dismiss layer.
    pub fn avatar_point(&mut self, label: &str) -> Point {
        let scope = Scope::List;
        let hit = self.hit(label, scope);
        let list = self.list_scrollable();
        Point::new(list.bounds.x + 44.0, hit.bounds.y + hit.bounds.height * 0.5)
    }

    /// Scroll inside a named scrollable (`view::THREAD`) using real wheel
    /// events. Positive `lines_up` scrolls toward older content.
    pub fn wheel(&mut self, scroll_id: &str, lines_up: f32, lines_right: f32) {
        let info = self.probe().scroll(scroll_id).cloned().unwrap_or_else(|| panic!("no scrollable {scroll_id}"));
        let point = Point::new(
            info.bounds.x + info.bounds.width * 0.5,
            info.bounds.y + info.bounds.height * 0.5,
        );
        self.move_to(point);
        self.dispatch(Event::Mouse(mouse::Event::WheelScrolled {
            // Pixels move at once; whole notches glide over several frames.
            delta: mouse::ScrollDelta::Pixels { x: lines_right * 60.0, y: lines_up * 60.0 },
        }));
    }

    /// Point over the thread's jump-to-latest button when it is presented.
    /// The thread area is anchored bottom-right with 18 px right and 16 px
    /// bottom padding around a 40 px round button (see `view::jump_latest`).
    pub fn jump_latest_point(&mut self) -> Point {
        let area = self.thread_scrollable().bounds;
        Point::new(area.x + area.width - 18.0 - 20.0, area.y + area.height - 16.0 - 20.0)
    }

    pub fn click_jump_latest(&mut self) {
        let point = self.jump_latest_point();
        self.click(point);
    }

    fn key_event(&mut self, key: keyboard::Key, text: Option<&str>, modifiers: keyboard::Modifiers) {
        let text = text.map(Into::into);
        let pressed = Event::Keyboard(keyboard::Event::KeyPressed {
            key: key.clone(),
            modified_key: key.clone(),
            physical_key: key::Physical::Unidentified(key::NativeCode::Unidentified),
            location: keyboard::Location::Standard,
            modifiers,
            text,
            repeat: false,
        });
        let released = Event::Keyboard(keyboard::Event::KeyReleased {
            key: key.clone(),
            modified_key: key,
            physical_key: key::Physical::Unidentified(key::NativeCode::Unidentified),
            location: keyboard::Location::Standard,
            modifiers,
        });
        self.dispatch(pressed);
        self.dispatch(released);
    }

    /// Type text into whichever widget currently has keyboard focus.
    pub fn type_text(&mut self, text: &str) {
        for ch in text.chars() {
            let s = ch.to_string();
            self.key_event(
                keyboard::Key::Character(s.as_str().into()),
                Some(&s),
                keyboard::Modifiers::NONE,
            );
        }
    }

    pub fn press(&mut self, key: keyboard::Key, modifiers: keyboard::Modifiers) { self.key_event(key, None, modifiers); }

    pub fn press_enter(&mut self) {
        self.key_event(keyboard::Key::Named(Named::Enter), None, keyboard::Modifiers::NONE);
    }

    pub fn press_backspace(&mut self) {
        self.key_event(keyboard::Key::Named(Named::Backspace), None, keyboard::Modifiers::NONE);
    }

    /// Simulate the app-level Escape subscription (closes menu, then reply,
    /// then search, then settings, then chat).
    pub fn press_escape(&mut self) {
        self.system(Message::Key(Shortcut::Escape));
    }

    /// Simulate the app-level Ctrl+K / Ctrl+N subscription.
    pub fn press_search_shortcut(&mut self) {
        self.system(Message::Key(Shortcut::Search));
    }

    /// Resize through the same message the window subscription produces.
    pub fn resize(&mut self, width: f32, height: f32) {
        self.size = Size::new(width, height);
        self.feed(vec![Message::Resized(width, height)]);
        self.finish();
    }

    pub fn clipboard_text(&self) -> Option<String> {
        self.clipboard.borrow().contents.clone()
    }

    pub fn last_task_units(&self) -> usize {
        self.last_task_units
    }

    /// Extra diagnostics when a test assertion wants to explain a failure.
    pub fn diagnostics(&self) -> String {
        let tail: Vec<String> = self
            .app
            .thread
            .as_ref()
            .map(|t| {
                t.messages
                    .iter()
                    .rev()
                    .take(6)
                    .map(|m| m.text.lines().next().unwrap_or("").to_owned())
                    .collect()
            })
            .unwrap_or_default();
        format!(
            "chat={:?} limit={} len={} scroll={:?} menu={:?} screen={:?} loaded_tail={:?}",
            self.thread_chat(),
            self.thread_limit(),
            self.thread_len(),
            self.thread_scroll(),
            self.app.menu,
            self.app.screen,
            tail
        )
    }
}

#[allow(unused)]
fn _assert_paths(_: PathBuf, _: Duration, _: UnboundedSender<Message>) {}

#[path = "harness_tests.rs"]
#[cfg(test)]
mod tests;
