//! What takes the chat list's place: our own page with its settings, starred
//! messages and new groups. Also what a search finds, and the lock.
use super::bubble::{self, line};
use super::theme::Palette;
use super::widgets::*;
use super::{App, Element, Filter, Look, Menu, Message as M, ROW, Screen, view};
use crate::engine::{Account, Command};
use crate::platform;
use crate::store::{Flag, Hit, Hits};
use iced::widget::{button, column, container, image, operation, row, scrollable, stack, text_input};
use iced::{Center, Color, Fill, Task};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Page { Home, Profile, Account, Privacy, Choose(&'static str), Timer, Blocked, Lock, Chats, Notifications, Shortcuts, Help }

/// Everything here that can be typed into.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Field { Settings, Name, About, Handle, Group, People, Password, Again }

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Bulk { Read, Pin, Mute, Archive, Delete }

#[derive(Debug, Clone)]
pub enum Do {
    Type(Field, String),
    /// Starts changing a line of the profile, or gives up on it.
    Amend(Option<Field>),
    Save,
    Privacy(&'static str, &'static str),
    Timer(i64),
    Toggle(&'static str),
    PickPhoto,
    Photo(Option<PathBuf>),
    PhotoReady(Option<PathBuf>),
    NoPhoto,
    /// Opens somebody's photo large, growing from here, and brings its picture.
    View(String, iced::Point),
    Viewed(String, bool, Option<image::Handle>),
    Portrait(Option<image::Handle>),
    Member(String),
    Create,
    /// Starts or ends selecting chats, and ticks one.
    Select(bool),
    Tick(String),
    Bulk(Bulk),
    SetLock,
    DropLock,
    Lock,
    Unlock,
    Unblock(String),
    Copy(String),
    Unstar(String, String),
    /// Looks for what was typed, unless more was typed since.
    Seek(u64),
    Searched(String, Hits),
    /// Opens a chat at one of its messages.
    Show(String, String),
}

/// How long the window can be away before the lock closes.
const AWAY: std::time::Duration = std::time::Duration::from_secs(15 * 60);
pub const HEAD: f32 = 44.0;
const LOCK: &str = "lock";

#[derive(Default)]
pub struct Side {
    pub me: Option<String>,
    pub account: Option<Account>,
    read: Option<std::time::Instant>,
    typed: HashMap<Field, String>,
    amending: Option<Field>,
    /// Settings that were turned off; everything is on at first.
    off: HashSet<String>,
    members: Vec<String>,
    people: Vec<(String, String)>,
    pub starred: Vec<Hit>,
    pub calls: Vec<crate::store::CallRecord>,
    pub statuses: Vec<crate::store::StatusItem>,
    pub channels: Vec<crate::store::ChannelRow>,
    pub channel_link: String,
    pub active_status: Option<usize>,
    blocked: Vec<(String, String)>,
    portrait: Option<image::Handle>,
    pub hits: Hits,
    seek: u64,
    pub picked: Option<Vec<String>>,
    pub locked: bool,
    lock: Option<String>,
    wrong: Option<&'static str>,
    away: Option<std::time::Instant>,
    creating: bool,
}

const SWITCHES: [&str; 6] = ["notify_people", "notify_groups", "notify_words", "notify_sound", "auto_photos", "enter_sends"];

impl Side {
    pub fn load(meta: impl Fn(&str) -> Option<String>) -> Self {
        let lock = meta(LOCK).filter(|h| !h.is_empty());
        Self {
            me: meta("me"),
            off: SWITCHES.iter().filter(|k| meta(k).as_deref() == Some("off")).map(|k| (*k).to_owned()).collect(),
            locked: lock.is_some(),
            lock,
            ..Self::default()
        }
    }
    pub fn on(&self, key: &str) -> bool { !self.off.contains(key) }
    fn typed(&self, f: Field) -> &str { self.typed.get(&f).map_or("", String::as_str) }
    /// Everything about the account that logged out.
    pub fn forget(&mut self) { *self = Self { off: std::mem::take(&mut self.off), ..Self::default() }; }
    fn privacy(&self, key: &str) -> &str { self.account.as_ref().and_then(|a| a.privacy.get(key)).map_or("", String::as_str) }
}

fn sealed(password: &str) -> Option<String> {
    use argon2::password_hash::{PasswordHasher, SaltString, rand_core::OsRng};
    argon2::Argon2::default().hash_password(password.as_bytes(), &SaltString::generate(&mut OsRng)).ok().map(|h| h.to_string())
}

fn opens(password: &str, seal: &str) -> bool {
    use argon2::password_hash::{PasswordHash, PasswordVerifier};
    PasswordHash::new(seal).is_ok_and(|h| argon2::Argon2::default().verify_password(password.as_bytes(), &h).is_ok())
}

/// Makes the square JPEG that WhatsApp wants from any picture.
fn square_photo(from: &Path) -> Option<PathBuf> {
    let mut reader = ::image::ImageReader::open(from).ok()?.with_guessed_format().ok()?;
    let mut limits = ::image::Limits::default();
    limits.max_image_width = Some(12_000);
    limits.max_image_height = Some(12_000);
    limits.max_alloc = Some(512 * 1024 * 1024);
    reader.limits(limits);
    let i = reader.decode().ok()?;
    let side = i.width().min(i.height());
    let i = i.crop_imm((i.width() - side) / 2, (i.height() - side) / 2, side, side).resize_exact(640, 640, ::image::imageops::FilterType::Triangle).into_rgb8();
    let dir = platform::data_dir();
    for old in std::fs::read_dir(&dir).ok()?.flatten() {
        if old.file_name().to_string_lossy().starts_with("own-photo-") { let _ = std::fs::remove_file(old.path()); }
    }
    let path = dir.join(format!("own-photo-{}.jpg", crate::engine::now()));
    i.save(&path).ok()?;
    Some(path)
}

impl App {
    /// Moves to another screen, reading what it shows.
    pub fn go(&mut self, to: Screen) -> Task<M> {
        let from = std::mem::replace(&mut self.screen, to);
        self.turn = turn(from, to).map(|t| (from, t));
        self.turns += 1;
        // The list is built anew, and starts at its top.
        let place = if to == Screen::Chats && from != to { operation::scroll_to(view::CHATS, scrollable::AbsoluteOffset { x: None, y: Some(self.list_y) }) } else { Task::none() };
        self.menu = None;
        self.side.amending = None;
        self.side.wrong = None;
        self.side.picked = None;
        self.side.typed.clear();
        let mut focus = Task::none();
        match to {
            Screen::You(Page::Home | Page::Profile) => {
                // WhatsApp limits how often these can be read.
                if self.side.read.is_none_or(|at| at.elapsed().as_secs() > 300) || self.side.account.is_none() {
                    self.side.read = Some(std::time::Instant::now());
                    self.tell(Command::Account);
                }
                return Task::batch([self.portrait(), self.pump_avatars()]);
            }
            Screen::You(Page::Blocked) => self.side.blocked = self.store.blocked().unwrap_or_default(),
            Screen::Starred => self.side.starred = self.store.starred().unwrap_or_default(),
            Screen::Calls => self.side.calls = self.store.recent_calls().unwrap_or_default(),
            Screen::Updates => {
                self.side.statuses = self.store.statuses().unwrap_or_default();
                self.side.channels = self.store.channels().unwrap_or_default();
            }
            Screen::NewGroup => {
                self.side.members.clear();
                self.side.creating = false;
                self.side.people = self.store.people("").unwrap_or_default();
                focus = operation::focus(PEOPLE);
            }
            Screen::You(Page::Lock) => focus = operation::focus(PASSWORD),
            _ => {}
        }
        Task::batch([place, focus, self.pump_avatars()])
    }

    /// Our own photo, larger than the ones in lists.
    fn portrait(&self) -> Task<M> {
        let Some(path) = self.side.me.as_ref().and_then(|me| self.avatars.known.get(me)).cloned() else { return Task::none() };
        Task::perform(async move { tokio::task::spawn_blocking(move || super::decode_face(Path::new(&path), 240)).await.ok().flatten() }, |h| M::Panel(Do::Portrait(h)))
    }

    /// People whose photo a panel shows.
    pub fn panel_faces(&self) -> Vec<String> {
        let mut out = vec![];
        match self.screen {
            Screen::NewGroup => out.extend(self.side.people.iter().take(14).map(|p| p.0.clone())),
            Screen::Calls => out.extend(self.side.calls.iter().filter_map(|c| c.chat.clone()).take(14)),
            Screen::Updates => {
                out.extend(self.side.statuses.iter().map(|s| s.sender.clone()).take(10));
                out.extend(self.side.channels.iter().map(|c| c.id.clone()).take(10));
            }
            Screen::Communities => out.extend(self.chats.iter().filter(|c| c.community || c.parent.is_some()).map(|c| c.id.clone()).take(14)),
            Screen::You(Page::Blocked) => out.extend(self.side.blocked.iter().take(14).map(|p| p.0.clone())),
            Screen::Chats if !self.search.trim().is_empty() => {
                out.extend(self.side.hits.people.iter().chain(&self.side.hits.groups).take(14).map(|p| p.0.clone()));
            }
            _ => {}
        }
        if let Some((info, _)) = self.info_here() { out.extend(info.seen.iter().take(24).map(|s| s.id.clone())); }
        out.extend(self.side.me.clone());
        out
    }

    /// Asks for a search once typing pauses.
    pub fn seek(&mut self) -> Task<M> {
        self.side.seek += 1;
        let n = self.side.seek;
        if self.search.trim().is_empty() {
            self.side.hits = Hits::default();
            return Task::none();
        }
        Task::perform(async { tokio::time::sleep(std::time::Duration::from_millis(120)).await }, move |()| M::Panel(Do::Seek(n)))
    }

    /// Closes the lock if one was set.
    fn lock_up(&mut self) -> Task<M> {
        if self.side.lock.is_none() { return Task::none(); }
        let task = self.update(M::Close);
        self.side.locked = true;
        self.side.typed.clear();
        self.side.wrong = None;
        self.search.clear();
        self.sift();
        self.screen = Screen::Chats;
        self.turn = None;
        self.list_y = 0.0;
        self.sync_platform_call();
        self.share_presence();
        Task::batch([task, operation::focus(PASSWORD)])
    }

    /// The window came to the front or went to the back.
    pub fn seen(&mut self, front: bool) -> Task<M> {
        if !front {
            self.side.away = Some(std::time::Instant::now());
        } else if self.side.away.take().is_some_and(|at| at.elapsed() > AWAY) && !self.side.locked {
            return self.lock_up();
        }
        Task::none()
    }

    /// Whether this may happen behind the lock.
    pub fn allowed(&self, m: &M) -> bool {
        !self.side.locked
            || matches!(m, M::Engine(_) | M::ServiceTick | M::Window(_) | M::CloseWindow(_) | M::Resized(..) | M::Focus(_) | M::Closed | M::Turned | M::NoteDue(_) | M::Dismiss | M::Settled(_) | M::System(_) | M::LogOut | M::AvatarDecoded { .. })
            || matches!(m, M::StillDown { .. } | M::Menu(None | Some(Menu::LogOut)) | M::Panel(Do::Type(Field::Password, _) | Do::Unlock))
            || matches!(m, M::Call(_) | M::CallTick | M::CallDismiss(_) | M::PresenceTick | M::PresenceRefresh)
    }

    pub fn panel(&mut self, act: Do) -> Task<M> {
        match act {
            Do::Type(f, s) => {
                self.side.wrong = None;
                if f == Field::People {
                    self.side.people = self.store.people(s.trim()).unwrap_or_default();
                }
                let most = match f {
                    Field::Name => 25,
                    // An older About can be longer than what WhatsApp takes now.
                    Field::About => self.side.account.as_ref().map_or(0, |a| a.about.chars().count()).max(50), Field::Handle => 35, Field::Group => 100, _ => 200 };
                self.side.typed.insert(f, s.chars().take(most).collect());
                if f == Field::People { return self.pump_avatars(); }
            }
            Do::Amend(f) => {
                self.side.amending = f;
                let (Some(f), Some(a)) = (f, &self.side.account) else { return Task::none() };
                let now = match f { Field::Name => a.name.clone(), Field::About => a.about.clone(), _ => a.username.clone().unwrap_or_default() };
                self.side.typed.insert(f, now);
                return operation::focus(AMEND);
            }
            Do::Save => {
                let Some(f) = self.side.amending else { return Task::none() };
                let new = self.side.typed(f).trim().to_owned();
                if f == Field::Name && new.is_empty() { return Task::none(); }
                self.side.amending = None;
                let Some(a) = &mut self.side.account else { return Task::none() };
                let (mut name, mut about, mut username) = (None, None, None);
                match f {
                    Field::Name => { a.name.clone_from(&new); name = Some(new); }
                    Field::About => { a.about.clone_from(&new); about = Some(new); }
                    _ => { let new = new.trim_start_matches('@').to_owned(); a.username = Some(new.clone()).filter(|s| !s.is_empty()); username = Some(new); }
                }
                self.tell(Command::Profile { name, about, username });
            }
            Do::Privacy(name, value) => {
                if let Some(a) = &mut self.side.account { a.privacy.insert(name.into(), value.into()); }
                self.tell(Command::Privacy { name, value: value.into() });
            }
            Do::Timer(seconds) => {
                if let Some(a) = &mut self.side.account { a.timer = seconds; }
                self.tell(Command::Timer { seconds });
            }
            Do::Toggle(key) => {
                let on = !self.side.on(key);
                if on { self.side.off.remove(key); } else { self.side.off.insert(key.into()); }
                let _ = self.store.set_meta(key, if on { "on" } else { "off" });
            }
            Do::PickPhoto => { self.menu = None; return Task::perform(
                async { rfd::AsyncFileDialog::new().set_title("Choose a profile photo").add_filter("Pictures", &["jpg", "jpeg", "png", "webp"]).pick_file().await.map(|f| f.path().to_owned()) },
                |p| M::Panel(Do::Photo(p)),
            ); }
            Do::Photo(Some(from)) => return Task::perform(async move { tokio::task::spawn_blocking(move || square_photo(&from)).await.ok().flatten() }, |p| M::Panel(Do::PhotoReady(p))),
            Do::Photo(None) => {}
            Do::PhotoReady(None) => self.problem = Some("whats-rs could not read that picture.".into()),
            Do::PhotoReady(Some(path)) => {
                if let Some(me) = self.side.me.clone() {
                    self.avatars.missing.remove(&me);
                    self.avatars.known.insert(me, path.to_string_lossy().into_owned());
                }
                self.tell(Command::OwnPhoto { path: Some(path) });
                return Task::batch([self.portrait(), self.pump_avatars()]);
            }
            Do::NoPhoto => {
                self.menu = None;
                self.side.portrait = None;
                if let Some(me) = self.side.me.clone() {
                    self.avatars.known.remove(&me);
                    self.avatars.missing.insert(me);
                }
                self.tell(Command::OwnPhoto { path: None });
            }
            Do::View(id, from) => {
                self.viewer = None;
                self.viewer_from = from;
                self.closing = None;
                let known = self.avatars.known.get(&id).cloned();
                self.tell(Command::FullPhoto { chat: id.clone() });
                self.menu = Some(Menu::Photo(id.clone()));
                if let Some(path) = known { return look(id, path.into(), false); }
            }
            // The large one can come first.
            Do::Viewed(id, full, Some(h)) => if matches!(&self.menu, Some(Menu::Photo(now)) if *now == id) && (full || self.viewer.is_none()) { self.viewer = Some(h); },
            Do::Viewed(..) => {}
            Do::Portrait(h) => self.side.portrait = h,
            Do::Member(id) => {
                let m = &mut self.side.members;
                if let Some(at) = m.iter().position(|x| *x == id) { m.remove(at); } else { m.push(id); }
            }
            Do::Create => {
                let name = self.side.typed(Field::Group).trim().to_owned();
                if name.is_empty() || self.side.members.is_empty() || self.side.creating { return Task::none(); }
                self.side.creating = true;
                self.tell(Command::Group { name, people: self.side.members.clone() });
            }
            Do::Select(on) => {
                self.menu = None;
                self.side.picked = on.then(Vec::new);
            }
            Do::Tick(id) => if let Some(p) = &mut self.side.picked {
                if let Some(at) = p.iter().position(|x| *x == id) { p.remove(at); } else { p.push(id); }
            },
            Do::Bulk(what) => {
                let ids = self.side.picked.take().unwrap_or_default();
                if ids.is_empty() { return Task::none(); }
                if what == Bulk::Delete {
                    self.menu = Some(Menu::BulkDelete(ids));
                    return Task::none();
                }
                let all = |f: &dyn Fn(&crate::store::ChatRow) -> bool| ids.iter().filter_map(|id| self.chat(id)).all(f);
                let flag = match what {
                    Bulk::Read => None,
                    Bulk::Pin => Some(Flag::Pinned(!all(&|c| c.pinned))),
                    Bulk::Archive => Some(Flag::Archived(!all(&|c| c.archived))),
                    Bulk::Mute => Some(Flag::MutedUntil(if all(&|c| c.muted) { 0 } else { i64::MAX })),
                    Bulk::Delete => unreachable!(),
                };
                for chat in ids {
                    self.tell(match flag { Some(flag) => Command::Flag { chat, flag }, None => Command::Read { chat } });
                }
            }
            Do::SetLock => {
                let (one, two) = (self.side.typed(Field::Password).to_owned(), self.side.typed(Field::Again));
                if one.chars().count() < 6 { self.side.wrong = Some("Use at least 6 characters"); return Task::none(); }
                if one != two { self.side.wrong = Some("The passwords are not the same"); return Task::none(); }
                let seal = sealed(&one);
                if seal.as_ref().is_none_or(|s| self.store.set_meta(LOCK, s).is_err()) { self.side.wrong = Some("whats-rs could not save the password"); return Task::none(); }
                self.side.lock = seal;
                self.side.typed.clear();
            }
            Do::DropLock => {
                if !self.side.lock.as_ref().is_some_and(|s| opens(self.side.typed(Field::Password), s)) { self.side.wrong = Some("Wrong password"); return Task::none(); }
                if self.store.set_meta(LOCK, "").is_ok() { self.side.lock = None; }
                self.side.typed.clear();
            }
            Do::Lock => return if self.side.lock.is_some() { self.menu = None; self.lock_up() } else { self.go(Screen::You(Page::Lock)) },
            Do::Unlock => {
                if self.side.lock.as_ref().is_some_and(|s| opens(self.side.typed(Field::Password), s)) {
                    self.side.locked = false;
                    self.side.wrong = None;
                } else {
                    self.side.wrong = Some("Wrong password");
                }
                self.side.typed.clear();
                self.sync_platform_call();
                self.share_presence();
                self.watch_presence();
                return self.pump_avatars();
            }
            Do::Unblock(chat) => {
                self.side.blocked.retain(|b| b.0 != chat);
                self.tell(Command::Block { chat, blocked: false });
            }
            Do::Copy(s) => return iced::clipboard::write(s),
            Do::Unstar(chat, id) => {
                self.side.starred.retain(|h| h.chat != chat || h.id != id);
                self.tell(Command::Star { chat, id, starred: false });
            }
            Do::Seek(n) => {
                let q = self.search.trim().to_owned();
                if n != self.side.seek || q.is_empty() { return Task::none(); }
                let Some(path) = self.store.path() else { return Task::none() };
                return Task::perform(
                    async move {
                        let text = q.clone();
                        (q, tokio::task::spawn_blocking(move || crate::store::search(&path, &text)).await.ok().and_then(Result::ok).unwrap_or_default())
                    },
                    |(q, hits)| M::Panel(Do::Searched(q, hits)),
                );
            }
            Do::Searched(q, hits) => if q == self.search.trim() {
                self.side.hits = hits;
                return self.pump_avatars();
            },
            Do::Show(chat, id) => {
                let already = self.thread.as_ref().is_some_and(|t| t.chat == chat);
                let open = if already { Task::none() } else { self.enter(chat, false) };
                return Task::batch([open, self.update(M::Jump(id))]);
            }
        }
        Task::none()
    }
}

/// Reads a photo to look at.
pub fn look(id: String, path: PathBuf, full: bool) -> Task<M> {
    let read = move || {
        let mut reader = ::image::ImageReader::open(path).ok()?.with_guessed_format().ok()?;
        let mut limits = ::image::Limits::default();
        limits.max_image_width = Some(4096);
        limits.max_image_height = Some(4096);
        limits.max_alloc = Some(128 * 1024 * 1024);
        reader.limits(limits);
        let i = reader.decode().ok()?;
        let i = if i.width().max(i.height()) > 1280 { i.thumbnail(1280, 1280) } else { i }.into_rgba8();
        Some(image::Handle::from_rgba(i.width(), i.height(), i.into_raw()))
    };
    Task::perform(async move { tokio::task::spawn_blocking(read).await.ok().flatten() }, move |h| M::Panel(Do::Viewed(id.clone(), full, h)))
}

/// How WhatsApp moves between two panels. The profile and the pages behind the rail just appear.
fn turn(from: Screen, to: Screen) -> Option<bubble::Turn> {
    use bubble::Turn;
    let over = |s| matches!(s, Screen::Starred | Screen::NewGroup | Screen::You(Page::Lock));
    match (from, to) {
        (Screen::You(Page::Home), Screen::You(Page::Profile)) | (Screen::You(Page::Profile), Screen::You(Page::Home)) => None,
        (Screen::Chats, to) if over(to) => Some(Turn::Cover),
        (Screen::Starred | Screen::NewGroup, Screen::Chats) => Some(Turn::Uncover),
        (Screen::You(_), Screen::You(_)) if from != to && parent(to) == from => Some(Turn::Next),
        (Screen::You(_), Screen::You(_)) if from != to && parent(from) == to => Some(Turn::Back),
        _ => None,
    }
}

pub const PASSWORD: &str = "password";
pub const PEOPLE: &str = "people";
const AMEND: &str = "amend";

fn parent(s: Screen) -> Screen {
    match s {
        Screen::You(Page::Home) | Screen::Chats | Screen::Updates | Screen::Communities | Screen::Calls | Screen::Starred | Screen::NewGroup => Screen::Chats,
        Screen::You(Page::Choose(_) | Page::Timer | Page::Blocked | Page::Lock) => Screen::You(Page::Privacy),
        Screen::You(_) => Screen::You(Page::Home),
    }
}
pub fn back(s: Screen) -> M { M::Go(parent(s)) }

// --- pieces -------------------------------------------------------------------

fn input<'a>(p: &'static Palette, hint: &'a str, value: &'a str, f: Field) -> text_input::TextInput<'a, M> {
    text_input(hint, value).on_input(move |s| M::Panel(Do::Type(f, s))).size(15.0).line_height(iced::Pixels(20.0)).padding([10, 14]).style(move |_, status| text_input::Style {
        background: p.surface_raised.into(),
        border: iced::Border { radius: 20.0.into(), width: 1.0, color: if matches!(status, text_input::Status::Focused { .. }) { p.accent } else { p.surface_raised } },
        icon: p.ink_muted,
        placeholder: p.ink_muted,
        value: p.ink,
        selection: p.selection,
    })
}

fn words<'a>(p: &'static Palette, title: impl Into<std::borrow::Cow<'a, str>>, sub: impl Into<std::borrow::Cow<'a, str>>, ink: Color) -> Element<'a> {
    let sub = sub.into();
    let mut c = column![line(title, 16.0, 22.0, REGULAR, ink)].spacing(2).width(Fill);
    if !sub.is_empty() { c = c.push(line(sub, 14.0, 20.0, REGULAR, p.ink_muted)); }
    c.into()
}

fn wide<'a>(p: &'static Palette, inside: impl Into<Element<'a>>, m: Option<M>) -> Element<'a> {
    button(container(inside).height(68.0 - 8.0).align_y(Center)).width(Fill).padding([4, 14]).on_press_maybe(m).style(flat(None, p.surface_raised, p.ink, 12.0)).into()
}

fn entry<'a>(p: &'static Palette, i: &'static Icon, title: &'a str, sub: impl Into<std::borrow::Cow<'a, str>>, m: M) -> Element<'a> {
    wide(p, row![draw(i, 24.0, p.ink_muted), words(p, title, sub, p.ink)].spacing(18).align_y(Center), Some(m))
}

/// Leads to a page with one choice, which it already shows.
fn choice<'a>(p: &'static Palette, title: &'a str, now: impl Into<std::borrow::Cow<'a, str>>, m: M) -> Element<'a> {
    wide(p, row![words(p, title, now, p.ink), draw(&icon::next, 22.0, p.ink_muted)].spacing(12).align_y(Center), Some(m))
}

fn switch<'a>(p: &'static Palette, title: &'a str, sub: &'a str, on: bool, m: Option<M>) -> Element<'a> {
    let knob = boxed(gap(16.0, 16.0), if on { p.on_accent } else { p.ink_muted }, 8.0);
    let track = container(knob).width(40).height(24).padding([4, 4]).align_x(if on { iced::Right } else { iced::Left }).style(move |_| container::Style {
        border: iced::Border { color: if on { p.accent } else { p.line_strong }, width: 1.0, radius: 12.0.into() },
        ..fill(if on { p.accent } else { p.surface }, 12.0)
    });
    // Long explanations need more than one line.
    let mut c = column![line(title, 16.0, 22.0, REGULAR, p.ink)].spacing(2).width(Fill);
    if !sub.is_empty() { c = c.push(preview(sub, p.ink_muted)); }
    button(container(row![c, track].spacing(16).align_y(Center)).padding([9, 0])).width(Fill).padding([4, 14]).on_press_maybe(m).style(flat(None, p.surface_raised, p.ink, 12.0)).into()
}

fn radio<'a>(p: &'static Palette, title: &'a str, on: bool, m: M) -> Element<'a> {
    let dot: Element = if on { boxed(gap(10.0, 10.0), p.accent, 5.0).into() } else { gap(10.0, 10.0) };
    let ring = container(dot).center(20).style(move |_| container::Style { border: iced::Border { color: if on { p.accent } else { p.line_strong }, width: 2.0, radius: 10.0.into() }, ..container::Style::default() });
    button(row![ring, body(title, p.ink)].spacing(16).align_y(Center)).width(Fill).padding([11, 14]).on_press(m).style(flat(None, p.surface_raised, p.ink, 12.0)).into()
}

fn check<'a>(p: &'static Palette, on: bool) -> Element<'a> { draw(if on { &icon::checkbox } else { &icon::uncheck }, 22.0, if on { p.accent } else { p.ink_muted }).into() }

fn label<'a>(p: &'static Palette, s: &'a str) -> Element<'a> { container(strong(s, p.ink_muted)).padding(pad(14.0, 14.0, 6.0, 14.0)).into() }
fn note<'a>(p: &'static Palette, s: &'a str) -> Element<'a> { container(preview(s, p.ink_muted)).padding(pad(4.0, 14.0, 10.0, 14.0)).into() }

/// A panel's title with a way back, and what is below it.
fn sheet<'a>(a: &App, name: String, inside: impl Into<Element<'a>>) -> Element<'a> {
    let p = a.p;
    let head = row![tool(p, &icon::back, back(a.screen)), heading(name, p.ink)].spacing(8).align_y(Center).height(64).padding([0, 12]);
    column![head, scrollable(container(inside).width(Fill).padding(pad(0.0, 14.0, 20.0, 8.0))).height(Fill).direction(thin()).style(scroll(p))].into()
}

pub fn side(a: &App) -> Element<'_> {
    let key = |s: Screen| {
        use std::hash::{DefaultHasher, Hash, Hasher};
        let mut hasher = DefaultHasher::new();
        s.hash(&mut hasher);
        hasher.finish()
    };
    let gone = a.turn.map(|(from, how)| (key(from), panel(a, from), how));
    bubble::slide(gone, key(a.screen), panel(a, a.screen), a.turns)
}

fn panel(a: &App, screen: Screen) -> Element<'_> {
    let inside = match screen {
        Screen::Chats => view::list(a),
        Screen::Updates => updates_panel(a),
        Screen::Communities => communities_panel(a),
        Screen::Calls => calls_panel(a),
        Screen::Starred => starred(a),
        Screen::NewGroup => new_group(a),
        Screen::You(page) => you(a, page),
    };
    if screen == Screen::Chats { return inside; }
    boxed(inside, a.p.surface, 0.0).width(if a.size.0 < 800.0 { Fill } else { iced::Length::Fixed(a.list_width()) }).height(Fill).into()
}

// --- our own page ---------------------------------------------------------------

const EVERYONE: (&str, &str) = ("all", "Everyone");
const CONTACTS: (&str, &str) = ("contacts", "My contacts");
const NOBODY: (&str, &str) = ("none", "Nobody");

/// A privacy choice: its page's title, the question, and the answers.
fn asked(key: &str) -> (&'static str, &'static str, &'static [(&'static str, &'static str)]) {
    match key {
        "last" => ("Last seen and online", "Who can see my last seen", &[EVERYONE, CONTACTS, NOBODY]),
        "online" => ("Online", "Who can see when I'm online", &[EVERYONE, ("match_last_seen", "Same as last seen")]),
        "profile" => ("Profile picture", "Who can see my profile picture", &[EVERYONE, CONTACTS, NOBODY]),
        "status" => ("About", "Who can see my About", &[EVERYONE, CONTACTS, NOBODY]),
        "groupadd" => ("Groups", "Who can add me to groups", &[EVERYONE, CONTACTS]),
        "messages" => ("Messages", "Who can message me", &[EVERYONE, CONTACTS]),
        _ => ("Calls", "Calls from unknown numbers", &[("all", "Allow"), ("known", "Silence")]),
    }
}

fn answer(key: &str, value: &str) -> &'static str {
    match value {
        "contact_blacklist" => "My contacts except…",
        _ => asked(key).2.iter().find(|o| o.0 == value).map_or("", |o| o.1),
    }
}

fn lasts(seconds: i64) -> &'static str {
    match seconds { 0 => "Off", 86_400 => "24 hours", 604_800 => "7 days", 7_776_000 => "90 days", _ => "On" }
}

pub fn face(a: &App, size: f32) -> Element<'_> {
    let name = a.side.account.as_ref().map_or("", |x| x.name.as_str());
    let me = a.side.me.as_deref().unwrap_or_default();
    avatar(a.p, me, name, size, a.side.portrait.as_ref().filter(|_| size > 60.0).or_else(|| a.avatar(me)))
}

/// The button at the bottom of the rail.
pub fn rail_face(a: &App) -> Element<'_> {
    let on = matches!(a.screen, Screen::You(_));
    button(container(face(a, 26.0)).center(40)).padding(0).on_press(M::Go(Screen::You(Page::Home))).style(flat(on.then_some(a.p.surface_raised), a.p.surface_raised, a.p.ink, 20.0)).into()
}

fn you(a: &App, page: Page) -> Element<'_> {
    let p = a.p;
    let s = &a.side;
    let to = |page| M::Go(Screen::You(page));
    let act = |d: Do| M::Panel(d);
    let account = s.account.as_ref();
    let waiting = || -> Element<'_> { note(p, if a.link == crate::protocol::Link::Open { "Loading…" } else { "Connect to WhatsApp to see and change this." }) };
    match page {
        Page::Home => {
            let q = s.typed(Field::Settings).trim().to_lowercase();
            let all: [(&'static Icon, &str, &str, Page); 7] = [
                (&icon::person, "Profile", "Name, profile picture, username", Page::Profile),
                (&icon::key, "Account", "Phone number, account help", Page::Account),
                (&icon::lock, "Privacy", "Blocked contacts, disappearing messages", Page::Privacy),
                (&icon::chat, "Chats", "Theme, wallpaper, chat settings", Page::Chats),
                (&icon::bellring, "Notifications", "Messages, groups, sounds", Page::Notifications),
                (&icon::keyboard, "Keyboard shortcuts", "Quick actions", Page::Shortcuts),
                (&icon::help, "Help", "Help centre, privacy policy, versions", Page::Help),
            ];
            let mut c = column![].spacing(2);
            if q.is_empty() {
                let about = account.map_or("", |x| x.about.as_str());
                let big = button(face(a, 120.0)).padding(0).on_press(to(Page::Profile)).style(flat(None, Color::TRANSPARENT, p.ink, 60.0));
                let mut top = column![big].spacing(12).align_x(Center).width(Fill).padding(pad(8.0, 0.0, 14.0, 0.0));
                if account.is_some() { top = top.push(body(if about.is_empty() { "Share a thought" } else { about }, p.ink_muted)); }
                c = c.push(top);
            }
            for (i, title, sub, page) in all {
                if q.is_empty() || format!("{title} {sub}").to_lowercase().contains(&q) { c = c.push(entry(p, i, title, sub, to(page))); }
            }
            if q.is_empty() || "log out".contains(&q) {
                c = c.push(wide(p, row![draw(&icon::logout, 24.0, p.danger), line("Log out", 16.0, 22.0, REGULAR, p.danger)].spacing(18).align_y(Center), Some(M::Menu(Some(Menu::LogOut)))));
            }
            let name = account.map(|x| x.name.clone()).filter(|n| !n.is_empty()).unwrap_or_else(|| "You".into());
            let head = column![title(name, p.ink), input(p, "Search settings", s.typed(Field::Settings), Field::Settings)].spacing(14).padding(pad(18.0, 20.0, 10.0, 20.0));
            column![head, scrollable(container(c).padding(pad(0.0, 14.0, 20.0, 8.0))).height(Fill).direction(thin()).style(scroll(p))].into()
        }
        Page::Profile => {
            // What can be done with it shows on hover, and opens on a click.
            let veil = container(column![draw(&icon::edit, 24.0, Color::WHITE), body("Edit", Color::WHITE)].spacing(4).align_x(Center)).center(120).style(|_| fill(Color::from_rgba(0.0, 0.0, 0.0, 0.5), 60.0));
            let photo = button(iced::widget::hover(face(a, 120.0), veil)).padding(0).on_press(M::Menu(Some(Menu::OwnPhoto))).style(flat(None, Color::TRANSPARENT, p.ink, 60.0));
            let mut c = column![container(photo).center_x(Fill).padding(pad(8.0, 0.0, 12.0, 0.0))].spacing(2);
            let Some(x) = account else { return sheet(a, "Edit profile".into(), c.push(waiting())) };
            let handle = x.username.as_ref().map_or_else(String::new, |u| format!("@{u}"));
            for (f, name, i, now, hint, about) in [
                (Field::About, "About", &icon::smile, x.about.as_str(), "Share a thought", ""),
                (Field::Name, "Name", &icon::person, x.name.as_str(), "Your name", "People who have not saved you see this name."),
                (Field::Handle, "Username", &icon::at, handle.as_str(), "Choose a username", "Lets people message you without your number. Leave it empty to remove it."),
            ] {
                c = c.push(label(p, name));
                if s.amending == Some(f) {
                    let line = row![input(p, hint, s.typed(f), f).id(AMEND).on_submit(act(Do::Save)), tool(p, &icon::check, act(Do::Save)), tool(p, &icon::x, act(Do::Amend(None)))].spacing(4).align_y(Center);
                    c = c.push(container(line).padding([4, 14]));
                    if !about.is_empty() { c = c.push(note(p, about)); }
                } else {
                    let (shown, ink) = if now.is_empty() { (hint.to_owned(), p.ink_muted) } else { (now.to_owned(), p.ink) };
                    c = c.push(button(row![draw(i, 22.0, p.ink_muted), line(shown, 16.0, 22.0, REGULAR, ink), draw(&icon::edit, 20.0, p.ink_muted)].spacing(16).align_y(Center)).width(Fill).padding([11, 14]).on_press(act(Do::Amend(Some(f)))).style(flat(None, p.surface_raised, p.ink, 12.0)));
                }
            }
            let phone = crate::store::number(s.me.as_deref().unwrap_or_default());
            c = c.push(label(p, "Phone")).push(row![draw(&icon::phone, 22.0, p.ink_muted), line(phone.clone(), 16.0, 22.0, REGULAR, p.ink), tool(p, &icon::copy, act(Do::Copy(phone)))].spacing(16).align_y(Center).padding([2, 14]));
            sheet(a, "Edit profile".into(), c)
        }
        Page::Account => sheet(a, "Account".into(), column![
            wide(p, row![draw(&icon::phone, 24.0, p.ink_muted), words(p, "Phone number", crate::store::number(s.me.as_deref().unwrap_or_default()), p.ink)].spacing(18).align_y(Center), None),
            entry(p, &icon::help, "Account help", "Asking for your data, deleting your account", M::Browse("https://faq.whatsapp.com".into())),
            note(p, "Both of these can only be done in WhatsApp on your phone."),
        ].spacing(2)),
        Page::Privacy => {
            let mut c = column![label(p, "Who can see my personal info")].spacing(2);
            if account.is_some() {
                let shown = |key: &'static str| answer(key, s.privacy(key));
                for key in ["last", "profile", "status"] { c = c.push(choice(p, asked(key).0, shown(key), to(Page::Choose(key)))); }
                let read = s.privacy("readreceipts") != "none";
                c = c
                    .push(switch(p, "Read receipts", "If turned off, you won't send or receive read receipts. They are always sent for group chats.", read, Some(act(Do::Privacy("readreceipts", if read { "none" } else { "all" })))))
                    .push(label(p, "Disappearing messages"))
                    .push(choice(p, "Default message timer", lasts(account.map_or(0, |x| x.timer)), to(Page::Timer)))
                    .push(label(p, "Who can reach me"));
                for key in ["groupadd", "calladd", "messages"] {
                    if !s.privacy(key).is_empty() { c = c.push(choice(p, asked(key).0, shown(key), to(Page::Choose(key)))); }
                }
            } else {
                c = c.push(waiting());
            }
            sheet(a, "Privacy".into(), c
                .push(choice(p, "Blocked contacts", "", to(Page::Blocked)))
                .push(label(p, "On this computer"))
                .push(choice(p, "App lock", if s.lock.is_some() { "On" } else { "Off" }, to(Page::Lock))))
        }
        Page::Choose(key) => {
            let mut c = column![].spacing(2);
            let keys: &[&'static str] = if key == "last" { &["last", "online"] } else { std::slice::from_ref(&key) };
            // `key` is one of the names `asked` knows, which all live for ever.
            for &key in keys {
                let (_, question, options) = asked(key);
                let now = s.privacy(key);
                c = c.push(label(p, question));
                for &(value, name) in options { c = c.push(radio(p, name, now == value, act(Do::Privacy(key, value)))); }
                if now == "contact_blacklist" { c = c.push(radio(p, "My contacts except…", true, to(Page::Choose(key)))).push(note(p, "Who is left out can only be changed on your phone.")); }
            }
            sheet(a, asked(key).0.into(), c)
        }
        Page::Timer => {
            let now = account.map_or(0, |x| x.timer);
            let mut c = column![label(p, "Start new chats with messages that disappear after")].spacing(2);
            for seconds in [0, 86_400, 604_800, 7_776_000] { c = c.push(radio(p, lasts(seconds), now == seconds, act(Do::Timer(seconds)))); }
            sheet(a, "Default message timer".into(), c.push(note(p, "This does not change the chats you already have.")))
        }
        Page::Blocked => {
            let mut c = column![].spacing(2);
            if s.blocked.is_empty() { c = c.push(note(p, "You have not blocked anyone.")); }
            for (id, name) in &s.blocked {
                c = c.push(container(row![avatar(p, id, name, 40.0, a.avatar(id)), line(name.as_str(), 16.0, 22.0, REGULAR, p.ink), outline(p, "Unblock", p.ink, act(Do::Unblock(id.clone())))].spacing(14).align_y(Center)).padding([8, 14]));
            }
            sheet(a, "Blocked contacts".into(), c)
        }
        Page::Lock => {
            let pass = |hint, f, m: Do| input(p, hint, s.typed(f), f).secure(true).on_submit(M::Panel(m));
            let mut c = if s.lock.is_some() {
                column![
                    body("whats-rs asks for your password when it starts, and after 15 minutes in the background.", p.ink_muted),
                    primary(p, "Lock now", Some(act(Do::Lock))),
                    strong("Turn off app lock", p.ink_muted),
                    pass("Your password", Field::Password, Do::DropLock).id(PASSWORD),
                    outline(p, "Turn off", p.danger, act(Do::DropLock)),
                ]
            } else {
                column![
                    body("Asks for a password when whats-rs starts, and after 15 minutes in the background. If you forget it, you can log out and link whats-rs again.", p.ink_muted),
                    pass("New password", Field::Password, Do::SetLock).id(PASSWORD),
                    pass("The same password again", Field::Again, Do::SetLock),
                    primary(p, "Turn on", Some(act(Do::SetLock))),
                    meta("This keeps people out of the window. It does not encrypt the files on this computer.", p.ink_muted),
                ]
            };
            if let Some(w) = s.wrong { c = c.push(body(w, p.danger)); }
            sheet(a, "App lock".into(), c.spacing(14).padding([4, 14]))
        }
        Page::Chats => {
            let mut c = column![label(p, "Theme")].spacing(2);
            for (name, l) in [("Light", Look::Light), ("Dark", Look::Dark), ("System default", Look::System)] { c = c.push(radio(p, name, a.look() == l, M::Look(l))); }
            sheet(a, "Chats".into(), c
                .push(label(p, "Chat settings"))
                .push(switch(p, "Wallpaper drawings", "", a.pattern, Some(M::Pattern(!a.pattern))))
                .push(switch(p, "Download photos automatically", "Otherwise they load when you click them.", s.on("auto_photos"), Some(act(Do::Toggle("auto_photos")))))
                .push(switch(p, "Enter is send", "Otherwise Enter starts a new line and Ctrl+Enter sends.", s.on("enter_sends"), Some(act(Do::Toggle("enter_sends"))))))
        }
        Page::Notifications => {
            let flip = |title, sub, key| switch(p, title, sub, s.on(key), Some(M::Panel(Do::Toggle(key))));
            sheet(a, "Notifications".into(), column![
                flip("Messages", "", "notify_people"),
                flip("Groups", "", "notify_groups"),
                flip("Show previews", "Shows the message in the notification.", "notify_words"),
                flip("Play sound", "", "notify_sound"),
            ].spacing(2))
        }
        Page::Shortcuts => {
            let mut c = column![].spacing(2);
            for (what, keys) in [("Search chats", "Ctrl K"), ("New chat", "Ctrl N"), ("Close, step by step", "Esc"), ("Send", if s.on("enter_sends") { "Enter" } else { "Ctrl Enter" }), ("New line", if s.on("enter_sends") { "Shift Enter" } else { "Enter" }), ("Reply", "Double-click beside a message")] {
                c = c.push(row![container(body(what, p.ink)).width(Fill), boxed(meta(keys, p.ink), p.surface_raised, 6.0).padding([4, 8])].align_y(Center).padding([9, 14]));
            }
            sheet(a, "Keyboard shortcuts".into(), c)
        }
        Page::Help => sheet(a, "Help".into(), column![
            entry(p, &icon::help, "WhatsApp Help Centre", "faq.whatsapp.com", M::Browse("https://faq.whatsapp.com".into())),
            entry(p, &icon::shield, "Terms and Privacy Policy", "whatsapp.com/legal", M::Browse("https://www.whatsapp.com/legal".into())),
            note(p, "whats-rs is an independent app. It is not made or supported by WhatsApp."),
            container(meta(format!("whats-rs {} · Baileys {}", env!("CARGO_PKG_VERSION"), a.baileys), p.ink_muted)).padding([4, 14]),
        ].spacing(2)),
    }
}

// --- starred messages and groups ---------------------------------------------------

fn starred(a: &App) -> Element<'_> {
    let p = a.p;
    let mut c = column![].spacing(2);
    if a.side.starred.is_empty() { c = c.push(note(p, "No starred messages. Star a message from its menu to find it here.")); }
    for h in &a.side.starred {
        let unstar = tool(p, &icon::star, M::Panel(Do::Unstar(h.chat.clone(), h.id.clone())));
        c = c.push(row![container(found(a, h, "")).width(Fill), unstar].align_y(Center));
    }
    sheet(a, "Starred messages".into(), c)
}

fn sidebar_tab<'a>(a: &'a App, heading_text: String, body_col: iced::widget::Column<'a, M>) -> Element<'a> {
    let p = a.p;
    let head = container(row![title(heading_text, p.ink).width(Fill)].align_y(Center))
        .width(Fill)
        .height(64.0)
        .padding([0, 20])
        .align_y(Center);
    column![
        head,
        scrollable(container(body_col).padding([4, 10]).width(Fill)).height(Fill).direction(thin()).style(scroll(p)),
    ]
    .width(Fill)
    .height(Fill)
    .into()
}

fn when(ts: i64) -> String {
    chrono::DateTime::from_timestamp(ts, 0).map_or_else(String::new, |t| t.with_timezone(&chrono::Local).format("%d/%m %H:%M").to_string())
}

fn calls_panel(a: &App) -> Element<'_> {
    let p = a.p;
    let mut c = column![
        choice(p, "Create call link", "Share a link for a voice or video call", M::Menu(Some(Menu::CallLink))),
        choice(p, "Join a call link", "Paste a WhatsApp call link to join", M::Menu(Some(Menu::JoinCall))),
        boxed(iced::widget::Space::new().height(1), p.line, 0.0).width(Fill),
        label(p, "Recent"),
    ].spacing(4).width(Fill);
    if a.side.calls.is_empty() {
        c = c.push(note(p, "No recent calls yet. Start a voice or video call from any chat, or create a call link above."));
    }
    for r in &a.side.calls {
        let dir = match (r.direction.as_str(), r.reason.as_deref()) {
            ("incoming", Some("missed" | "no_answer")) => "Missed",
            ("incoming", _) => "Incoming",
            _ => "Outgoing",
        };
        let kind = if r.video { "Video" } else { "Voice" };
        let sub = format!("{dir} {kind} · {}", when(r.ts));
        let face_id = r.chat.as_deref().unwrap_or("");
        let mut line = row![
            avatar(p, face_id, &r.name, 40.0, a.avatar(face_id)),
            column![heading(&r.name, p.ink), meta(sub, if dir == "Missed" { p.danger } else { p.ink_muted })].spacing(2).width(Fill),
        ].spacing(12).align_y(Center);
        if let Some(chat) = &r.chat {
            line = line
                .push(tool(p, &icon::phone, M::StartCall { chat: chat.clone(), video: false }))
                .push(tool(p, &icon::video, M::StartCall { chat: chat.clone(), video: true }));
        }
        let item = container(line).padding([8, 10]);
        if let Some(chat) = &r.chat {
            c = c.push(button(item).width(Fill).padding(0).on_press(M::Open(chat.clone())).style(flat(None, p.surface_raised, p.ink, 12.0)));
        } else {
            c = c.push(item);
        }
    }
    sidebar_tab(a, "Calls".into(), c)
}

fn updates_panel(a: &App) -> Element<'_> {
    let p = a.p;
    let mut c = column![label(p, "Status updates")].spacing(4).width(Fill);
    if a.side.statuses.is_empty() {
        c = c.push(note(p, "No status updates received yet. Status posts from contacts appear here as they arrive."));
    }
    for (idx, s) in a.side.statuses.iter().enumerate() {
        let preview_text = if !s.text.trim().is_empty() {
            s.text.clone()
        } else {
            format!("[{}]", s.kind)
        };
        let row_ui = row![
            avatar(p, &s.sender, &s.sender_name, 40.0, a.avatar(&s.sender)),
            column![
                row![heading(&s.sender_name, p.ink).width(Fill), meta(when(s.ts), p.ink_muted)].align_y(Center),
                preview(preview_text, p.ink_muted),
            ].spacing(2).width(Fill),
        ].spacing(12).align_y(Center);
        c = c.push(button(row_ui).width(Fill).padding([8, 10]).on_press(M::OpenStatus(idx)).style(flat(None, p.surface_raised, p.ink, 12.0)));
    }
    c = c.push(boxed(iced::widget::Space::new().height(1), p.line, 0.0).width(Fill));
    c = c.push(label(p, "Channels"));
    let join_bar = row![
        text_input("Channel link or invite code", &a.side.channel_link)
            .on_input(M::ChannelInput)
            .on_submit(M::JoinChannel)
            .size(14.0)
            .padding([8, 12])
            .width(Fill),
        primary(p, "Follow", (!a.side.channel_link.trim().is_empty()).then_some(M::JoinChannel)),
    ].spacing(8).align_y(Center);
    c = c.push(container(join_bar).padding([6, 8]));
    if a.side.channels.is_empty() {
        c = c.push(note(p, "No channels followed yet. Paste a whatsapp.com/channel/ link above to follow and read one."));
    }
    for ch in &a.side.channels {
        let row_ui = row![
            avatar(p, &ch.id, &ch.name, 40.0, a.avatar(&ch.id)),
            column![
                row![heading(&ch.name, p.ink).width(Fill), meta(if ch.ts > 0 { when(ch.ts) } else { String::new() }, p.ink_muted)].align_y(Center),
                preview(if ch.last.is_empty() { "Channel".to_owned() } else { ch.last.clone() }, p.ink_muted),
            ].spacing(2).width(Fill),
        ].spacing(12).align_y(Center);
        c = c.push(button(row_ui).width(Fill).padding([8, 10]).on_press(M::Open(ch.id.clone())).style(flat(None, p.surface_raised, p.ink, 12.0)));
    }
    sidebar_tab(a, "Updates".into(), c)
}

fn communities_panel(a: &App) -> Element<'_> {
    let p = a.p;
    let parents: Vec<_> = a.chats.iter().filter(|c| c.community).collect();
    let mut c = column![].spacing(4).width(Fill);
    if parents.is_empty() {
        c = c.push(note(p, "No communities synced yet. Communities you belong to will appear here with their linked groups."));
    }
    for comm in parents {
        c = c.push(label(p, &comm.name));
        let children: Vec<_> = a.chats.iter().filter(|g| g.parent.as_deref() == Some(&comm.id)).collect();
        if children.is_empty() {
            c = c.push(button(row![
                avatar(p, &comm.id, &comm.name, 36.0, a.avatar(&comm.id)),
                heading(&comm.name, p.ink).width(Fill),
            ].spacing(12).align_y(Center)).width(Fill).padding([8, 10]).on_press(M::Open(comm.id.clone())).style(flat(None, p.surface_raised, p.ink, 12.0)));
        } else {
            for g in children {
                let sub = g.last.as_ref().map_or_else(String::new, |l| l.text.clone());
                c = c.push(button(row![
                    avatar(p, &g.id, &g.name, 36.0, a.avatar(&g.id)),
                    column![heading(&g.name, p.ink), preview(sub, p.ink_muted)].spacing(2).width(Fill),
                ].spacing(12).align_y(Center)).width(Fill).padding([8, 10]).on_press(M::Open(g.id.clone())).style(flat(None, p.surface_raised, p.ink, 12.0)));
            }
        }
        c = c.push(boxed(iced::widget::Space::new().height(1), p.line, 0.0).width(Fill));
    }
    sidebar_tab(a, "Communities".into(), c)
}

fn new_group(a: &App) -> Element<'_> {
    let p = a.p;
    let s = &a.side;
    let mut list = column![].spacing(2);
    for (id, name) in &s.people {
        let on = s.members.contains(id);
        list = list.push(button(row![check(p, on), avatar(p, id, name, 40.0, a.avatar(id)), line(name.as_str(), 16.0, 22.0, REGULAR, p.ink)].spacing(14).align_y(Center)).width(Fill).padding([8, 14]).on_press(M::Panel(Do::Member(id.clone()))).style(flat(None, p.surface_raised, p.ink, 12.0)));
    }
    if s.people.is_empty() { list = list.push(note(p, "No contacts found")); }
    let named = !s.typed(Field::Group).trim().is_empty();
    let head = row![tool(p, &icon::back, back(a.screen)), heading("New group", p.ink)].spacing(8).align_y(Center).height(64).padding([0, 12]);
    let top = column![input(p, "Group name", s.typed(Field::Group), Field::Group), input(p, "Search contacts", s.typed(Field::People), Field::People).id(PEOPLE)].spacing(10).padding(pad(0.0, 20.0, 10.0, 20.0));
    let ready = named && !s.members.is_empty() && !s.creating;
    let count = match s.members.len() { 0 => "Choose who to add".to_owned(), 1 => "1 person".to_owned(), n => format!("{n} people") };
    let foot = row![container(preview(count, p.ink_muted)).width(Fill), primary(p, if s.creating { "Creating…" } else { "Create group" }, ready.then_some(M::Panel(Do::Create)))].align_y(Center).padding([12, 20]);
    column![head, top, scrollable(container(list).padding(pad(0.0, 14.0, 10.0, 8.0))).height(Fill).direction(thin()).style(scroll(p)), foot].into()
}

// --- search ---------------------------------------------------------------------

/// Where `q` is in `text`, whatever the case.
fn spot(text: &str, q: &str) -> Option<std::ops::Range<usize>> {
    let want: Vec<char> = q.chars().flat_map(char::to_lowercase).collect();
    if want.is_empty() { return None; }
    text.char_indices().find_map(|(from, _)| {
        let mut left = want.iter().peekable();
        for (at, c) in text[from..].char_indices() {
            for l in c.to_lowercase() {
                if left.next() != Some(&l) { return None; }
                if left.peek().is_none() { return Some(from..from + at + c.len_utf8()); }
            }
        }
        None
    })
}

/// One line of `text` with what was looked for in green.
pub fn lit<'a>(p: &'static Palette, text: &'a str, q: &str, size: f32, height: f32, ink: Color) -> Element<'a> {
    let Some(at) = spot(text, q) else { return line(text, size, height, REGULAR, ink) };
    let parts = vec![(&text[..at.start], None, None), (&text[at.clone()], Some(p.accent), None), (&text[at.end..], None, None)];
    container(bubble::words(parts.into_iter().filter(|s| !s.0.is_empty()).collect(), size, height, ink)).width(Fill).height(height).clip(true).into()
}

/// The part of a message around what was looked for, on one line.
fn around<'a>(h: &'a Hit, q: &str) -> (&'a str, bool) {
    let whole = h.text.trim();
    let Some(at) = spot(whole, q) else { return (whole.lines().next().unwrap_or_default(), false) };
    let line = whole[..at.start].rfind('\n').map_or(0, |i| i + 1);
    let end = whole[at.end..].find('\n').map_or(whole.len(), |i| at.end + i);
    let before = whole[line..at.start].chars().count();
    if before <= 24 { return (&whole[line..end], line > 0); }
    // Starts at a word, a little before.
    let near = whole[..at.start].char_indices().rev().nth(20).map_or(line, |(i, _)| i);
    let from = whole[near..at.start].find(' ').map_or(near, |i| near + i + 1);
    (&whole[from..end], true)
}

/// A message found somewhere: its chat, when, and the words.
fn found<'a>(a: &'a App, h: &'a Hit, q: &str) -> Element<'a> {
    let p = a.p;
    let chat: std::borrow::Cow<'a, str> = a.chat(&h.chat).map_or_else(|| crate::store::number(&h.chat).into(), |c| c.name.as_str().into());
    let (words, cut) = around(h, q);
    let mut second = row![].align_y(Center).height(22.0).width(Fill);
    if h.from_me { second = second.push(ticks(p, h.status, p.ink_muted)).push(gap(4.0, 1.0)); }
    else if h.chat.ends_with("@g.us") && !h.sender.is_empty() { second = second.push(preview(format!("{}: ", h.sender.chars().take(24).collect::<String>()), p.ink_muted)); }
    if cut { second = second.push(preview("…", p.ink_muted)); }
    second = second.push(if words.is_empty() { line(crate::store::label(&h.kind), 14.0, 20.0, REGULAR, p.ink_muted) } else { lit(p, words, q, 14.0, 20.0, p.ink_muted) });
    let first = row![line(chat, 16.0, 22.0, REGULAR, p.ink), meta(view::time(h.ts), p.ink_muted)].spacing(8).align_y(Center).height(22.0);
    button(container(column![first, second].spacing(4)).height(ROW).align_y(Center)).width(Fill).padding(pad(0.0, 15.0, 0.0, 12.0)).on_press(M::Panel(Do::Show(h.chat.clone(), h.id.clone()))).style(flat(None, p.surface_raised, p.ink, 12.0)).into()
}

/// What is shown below the search box: chats first, then everything else.
/// Only rows near the window are built.
pub fn results<'a>(a: &'a App, chat: impl Fn(usize) -> Element<'a>) -> Element<'a> {
    let p = a.p;
    let q = a.search.trim();
    let hits = &a.side.hits;
    let (from, to) = (a.list_y - ROW * 3.0, a.list_y + a.size.1 + ROW * 3.0);
    let mut col = column![].width(Fill);
    let (mut y, mut skipped) = (0.0, 0.0);
    let mut put = |h: f32, make: &dyn Fn() -> Element<'a>| {
        if y + h > from && y < to {
            if skipped > 0.0 { col = std::mem::replace(&mut col, column![]).push(gap(1.0, skipped)); skipped = 0.0; }
            col = std::mem::replace(&mut col, column![]).push(container(make()).width(Fill).height(h).align_y(Center));
        } else {
            skipped += h;
        }
        y += h;
    };
    let head = |s: &'static str| container(body(s, p.accent)).padding(pad(6.0, 0.0, 0.0, 12.0)).into();
    let with_face = |id: &'a str, name: &str, photo: &str, words: Element<'a>| -> Element<'a> {
        button(row![avatar(p, photo, name, 48.0, a.avatar(photo)), words].spacing(12).align_y(Center)).width(Fill).padding([12, 12]).on_press(M::Open(id.to_owned())).style(flat(None, p.surface_raised, p.ink, 12.0)).into()
    };
    if !a.shown.is_empty() {
        put(HEAD, &|| head("Chats"));
        for i in 0..a.shown.len() { put(ROW, &|| chat(i)); }
    }
    if !hits.people.is_empty() {
        put(HEAD, &|| head("Contacts"));
        for (id, name) in &hits.people { put(ROW, &|| with_face(id, name, id, column![lit(p, name, q, 16.0, 22.0, p.ink), preview(crate::store::number(id), p.ink_muted)].spacing(4).width(Fill).into())); }
    }
    let groups: Vec<_> = hits.groups.iter().filter_map(|(id, who)| Some((a.chat(id)?, who.as_str()))).filter(|(c, _)| !a.shown.iter().any(|&i| a.chats[i].id == c.id)).collect();
    if !groups.is_empty() {
        put(HEAD, &|| head("Groups in common"));
        for (c, who) in &groups {
            put(ROW, &|| {
                let line_two = container(bubble::words(vec![(*who, Some(p.accent), None), (" is also in this group", None, None)], 14.0, 20.0, p.ink_muted)).height(20.0).clip(true);
                with_face(&c.id, &c.name, &c.id, column![line(c.name.as_str(), 16.0, 22.0, REGULAR, p.ink), line_two].spacing(4).width(Fill).into())
            });
        }
    }
    if !hits.messages.is_empty() {
        put(HEAD, &|| head("Messages"));
        for h in &hits.messages { put(ROW, &|| found(a, h, q)); }
    }
    let nothing = y == 0.0;
    if skipped > 0.0 { col = col.push(gap(1.0, skipped)); }
    if nothing && a.new_number().is_none() { col = col.push(container(body("No chats, contacts or messages found", p.ink_muted)).center_x(Fill).padding([24, 8])); }
    col.into()
}

/// The top of the list while chats are being selected.
pub fn picking<'a>(a: &'a App, picked: &[String]) -> Element<'a> {
    let p = a.p;
    let on = !picked.is_empty();
    let act = |i: &'static Icon, b: Bulk| round(i, M::Panel(Do::Bulk(b)), None, p.surface_raised, if on { p.ink } else { p.ink_muted });
    row![
        tool(p, &icon::x, M::Panel(Do::Select(false))),
        container(heading(format!("{} selected", picked.len()), p.ink)).width(Fill),
        act(&icon::delivered, Bulk::Read),
        act(&icon::pin, Bulk::Pin),
        act(&icon::belloff, Bulk::Mute),
        act(&icon::archive, Bulk::Archive),
        act(&icon::trash, Bulk::Delete),
    ]
    .spacing(2)
    .align_y(Center)
    .height(40.0)
    .into()
}

pub fn tick<'a>(a: &App, id: &str) -> Option<Element<'a>> { a.side.picked.as_ref().map(|k| check(a.p, k.iter().any(|x| x == id))) }

/// Covers the whole window until the password is right.
pub fn locked(a: &App) -> Element<'_> {
    let p = a.p;
    let mut c = column![
        boxed(draw(&icon::lock, 32.0, p.accent), p.accent_soft, 36.0).center(72),
        title("whats-rs is locked", p.ink),
        input(p, "Password", a.side.typed(Field::Password), Field::Password).id(PASSWORD).secure(true).on_submit(M::Panel(Do::Unlock)).width(280),
        primary(p, "Unlock", Some(M::Panel(Do::Unlock))),
    ]
    .spacing(18)
    .align_x(Center);
    if let Some(w) = a.side.wrong { c = c.push(body(w, p.danger)); }
    let out = button(preview("Forgot it? Log out", p.ink_muted)).padding(8).on_press(M::Menu(Some(Menu::LogOut))).style(flat(None, p.surface_raised, p.ink_muted, 8.0));
    stack![container(c).center(Fill), container(out).center_x(Fill).align_bottom(Fill).padding(20)].into()
}

/// What can be done with our own photo.
pub fn photo_menu(a: &App) -> Vec<Option<(&'static Icon, &'static str, M)>> {
    let upload = Some((&icon::folder, "Upload photo", M::Panel(Do::PickPhoto)));
    let Some(me) = a.side.me.clone().filter(|me| a.avatars.known.contains_key(me)) else { return vec![upload] };
    // Where the photo is on the profile page.
    let from = iced::Point::new(view::RAIL_W + a.list_width() / 2.0 - 3.0, 132.0);
    vec![Some((&icon::eye, "View photo", M::Panel(Do::View(me, from)))), upload, None, Some((&icon::trash, "Remove photo", M::Menu(Some(Menu::DropPhoto))))]
}

/// The top of a photo that fills the window.
pub fn photo_head<'a>(a: &'a App, id: &'a str) -> Element<'a> {
    let own = a.side.me.as_deref() == Some(id);
    let name = if own { a.side.account.as_ref().map_or_else(|| "You".into(), |x| x.name.clone()) } else { a.chat(id).map_or_else(|| crate::store::number(id), |c| c.name.clone()) };
    let close = tool(a.p, &icon::x, M::Menu(None));
    let row = row![avatar(a.p, id, &name, 40.0, a.avatar(id)), line(name.clone(), 16.0, 22.0, REGULAR, a.p.ink), close].spacing(14).align_y(Center);
    container(row).width(Fill).height(60).padding([10, 20]).into()
}

/// The menu behind the list's three dots.
pub fn app_menu() -> [Option<(&'static Icon, &'static str, M)>; 10] {
    [
        Some((&icon::add, "New group", M::Go(Screen::NewGroup))),
        Some((&icon::archive, "Archived", M::Filter(Filter::Archived))),
        Some((&icon::star, "Starred messages", M::Go(Screen::Starred))),
        Some((&icon::phone, "Join call link", M::Menu(Some(Menu::JoinCall)))),
        Some((&icon::checkbox, "Select chats", M::Panel(Do::Select(true)))),
        Some((&icon::delivered, "Mark all as read", M::MarkAllRead)),
        None,
        Some((&icon::lock, "App lock", M::Panel(Do::Lock))),
        Some((&icon::logout, "Log out", M::Menu(Some(Menu::LogOut)))),
        Some((&icon::x, "Quit", M::Quit)),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_words_whatever_the_case() {
        assert_eq!(spot("Hello World", "world"), Some(6..11));
        assert_eq!(spot("नमस्ते दुनिया", "दुनिया").map(|r| r.len()), Some("दुनिया".len()));
        assert_eq!(spot("İstanbul", "s"), Some(2..3));
        assert_eq!(spot("abc", "x"), None);
        let hit = |text: &str| Hit { chat: String::new(), id: String::new(), ts: 0, text: text.into(), kind: "text".into(), from_me: false, status: 0, sender: String::new() };
        assert_eq!(around(&hit("first\nthe second line\nthird"), "second"), ("the second line", true));
        let long = hit("a long way before the thing that everybody is looking for here");
        let (words, cut) = around(&long, "looking");
        assert!(cut && words.contains("looking for here") && !words.starts_with(' ') && words.len() < 45, "{words}");
    }

    #[test]
    fn the_lock_opens_only_with_its_password() {
        let seal = sealed("open sesame").unwrap();
        assert!(!seal.contains("sesame"));
        assert!(opens("open sesame", &seal) && !opens("open", &seal) && !opens("", "") && !opens("x", "nonsense"));
    }
}
