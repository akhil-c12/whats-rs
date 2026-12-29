//! Frame-time bench: the real App and view, synthetic chats, the real renderer.
use super::*;
use iced::advanced::{clipboard, graphics::Viewport, renderer};
use iced::{Color, Event, Point, Rectangle, Size, mouse};
use iced_runtime::user_interface::{Cache, UserInterface};
use std::time::{Duration, Instant};

struct Bench { app: App, cache: Option<Cache>, r: iced::Renderer, last: Vec<iced_tiny_skia::Layer>, px: tiny_skia::Pixmap, mask: tiny_skia::Mask, vp: Viewport, cur: mouse::Cursor, _rx: tokio::sync::mpsc::UnboundedReceiver<Command>, _d: tempfile::TempDir }
#[derive(Default, Clone, Copy)]
struct T { update: Duration, view: Duration, draw: Duration, paint: Duration, area: f32, rebuilt: bool }
impl T { fn total(&self) -> Duration { self.update + self.view + self.draw + self.paint } }
const W: u32 = 1900; const H: u32 = 1000; const S: f32 = 1.25;

impl Bench {
    fn new(chats: usize, per: usize) -> Self {
        let d = tempfile::tempdir().unwrap();
        let mut store = Store::open(&d.path().join("dak.db")).unwrap();
        store.set_meta("me", "919800000000@s.whatsapp.net").unwrap();
        store.set_meta("look", "dark").unwrap();
        let mut seq = 0;
        let mut ev = |j: String| { seq += 1; store.apply(seq, &serde_json::from_str(&j).unwrap(), 0).unwrap(); };
        for c in 0..chats {
            let id = format!("9198{c:08}@s.whatsapp.net");
            let n = if c < 3 { per } else { 1 };
            let ms: Vec<String> = (0..n).map(|i| format!(r#"{{"id":"m{c}-{i}","chat":"{id}","sender":"{id}","fromMe":{},"ts":{},"kind":"text","text":"{}","status":3}}"#, i % 3 == 0, 1_760_000_000 + i * 400 - c * 5000, "Some ordinary chat words that wrap around ÃƒÂ Ã‚Â¤Ã‚Â¹ÃƒÂ Ã‚Â¤Ã‚Â¿ÃƒÂ Ã‚Â¤Ã¢â‚¬Å¡ÃƒÂ Ã‚Â¤Ã‚Â¦ÃƒÂ Ã‚Â¥Ã¢â€šÂ¬ ÃƒÂ°Ã…Â¸Ã‹Å“Ã¢â€šÂ¬ ".repeat(1 + i % 5))).collect();
            ev(format!(r#"{{"event":"chats","chats":[{{"id":"{id}","ts":{},"unread":{},"name":"Person number {c}"}}]}}"#, 1_760_000_000 - c * 5000, c % 4));
            ev(format!(r#"{{"event":"messages","origin":"history","messages":[{}]}}"#, ms.join(",")));
        }
        for i in 0..per { if i % 6 == 0 { ev(format!(r#"{{"event":"reaction","chat":"919800000000@s.whatsapp.net","id":"m0-{i}","sender":"x","emoji":"ÃƒÂ°Ã…Â¸Ã¢â‚¬ËœÃ‚Â"}}"#)); } }
        let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
        let mut app = App::new(store, tx);
        app.link = Link::Open;
        app.size = (W as f32 / S, H as f32 / S - frame::BAR_H);
        for c in 0..chats { if c % 2 == 0 {
            let id = app.chats[c].id.clone();
            let px: Vec<u8> = (0..96 * 96).flat_map(|i| [i as u8, c as u8, 90, 255]).collect();
            app.avatars.known.insert(id.clone(), id.clone());
            app.avatars.handles.insert(id, CachedAvatar { handle: image::Handle::from_rgba(96, 96, px), used: 0 });
        } }
        for f in [&include_bytes!("../../assets/fonts/Roboto-Regular.ttf")[..], &include_bytes!("../../assets/fonts/Roboto-Medium.ttf")[..], &include_bytes!("../../assets/fonts/Roboto-Italic.ttf")[..], &include_bytes!("../../assets/fonts/Roboto-Bold.ttf")[..], &include_bytes!("../../assets/fonts/Roboto-BoldItalic.ttf")[..]] {
            iced::advanced::graphics::text::font_system().write().unwrap().load_font(std::borrow::Cow::Borrowed(f));
        }
        Self { app, cache: Some(Cache::default()), r: iced::Renderer::new(widgets::REGULAR, iced::Pixels(16.0)), last: vec![], px: tiny_skia::Pixmap::new(W, H).unwrap(), mask: tiny_skia::Mask::new(W, H).unwrap(), vp: Viewport::with_physical_size(Size::new(W, H), S), cur: mouse::Cursor::Unavailable, _rx: rx, _d: d }
    }
    fn frame(&mut self, events: &[Event]) -> T {
        for e in events { if let Event::Mouse(mouse::Event::CursorMoved { position }) = e { self.cur = mouse::Cursor::Available(*position); } }
        let mut t = T::default();
        let size = self.vp.logical_size();
        let mut ui = UserInterface::build(view::view(&self.app), size, self.cache.take().unwrap(), &mut self.r);
        let mut msgs = vec![];
        let at = Instant::now();
        let _ = ui.update(events, self.cur, &mut self.r, &mut clipboard::Null, &mut msgs);
        t.update = at.elapsed();
        if !msgs.is_empty() {
            t.rebuilt = true;
            let cache = ui.into_cache();
            let at = Instant::now();
            for m in msgs.drain(..) { drop(self.app.update(m)); }
            ui = UserInterface::build(view::view(&self.app), size, cache, &mut self.r);
            t.view = at.elapsed();
        }
        let at = Instant::now();
        let _ = ui.update(&[Event::Window(window::Event::RedrawRequested(Instant::now()))], self.cur, &mut self.r, &mut clipboard::Null, &mut msgs);
        ui.draw(&mut self.r, &self.app.theme(), &renderer::Style { text_color: Color::WHITE }, self.cur);
        t.draw = at.elapsed();
        self.cache = Some(ui.into_cache());
        for m in msgs { drop(self.app.update(m)); }
        let at = Instant::now();
        let full = Rectangle::with_size(size);
        let now = self.r.layers().to_vec();
        let dmg = if self.last.is_empty() { vec![full] } else { iced_tiny_skia::Layer::damage_all(&self.last, &now) };
        let dmg = iced_tiny_skia::fast::group(dmg, full);
        t.area = dmg.iter().map(|d| d.area()).sum::<f32>() / full.area();
        if !dmg.is_empty() { self.r.draw(&mut self.px.as_mut(), &mut self.mask, &self.vp, &dmg, Color::BLACK); }
        self.last = now;
        t.paint = at.elapsed();
        t
    }
    fn run(&mut self, name: &str, n: usize, mut ev: impl FnMut(usize) -> Vec<Event>) {
        let mut v: Vec<T> = (0..n).map(|i| { let e = ev(i); self.frame(&e) }).collect();
        let avg = |f: fn(&T) -> f64| v.iter().map(f).sum::<f64>() / n as f64;
        let ms = |d: Duration| d.as_secs_f64() * 1e3;
        let line = format!("upd {:5.2} view {:5.2} draw {:5.2} paint {:5.2} | area {:4.0}% rebuilt {:3.0}%", avg(|t| t.update.as_secs_f64() * 1e3), avg(|t| t.view.as_secs_f64() * 1e3), avg(|t| t.draw.as_secs_f64() * 1e3), avg(|t| t.paint.as_secs_f64() * 1e3), avg(|t| t.area as f64) * 100.0, avg(|t| t.rebuilt as u8 as f64) * 100.0);
        v.sort_by_key(T::total);
        println!("{name:<22} p50 {:6.2} p95 {:6.2} max {:6.2} ms | {line}", ms(v[n / 2].total()), ms(v[n * 95 / 100].total()), ms(v[n - 1].total()));
    }
    fn split(&mut self, name: &str) {
        let full = Rectangle::with_size(self.vp.logical_size());
        let ls = self.r.layers().to_vec();
        println!("{name}: layers {} quads {} prims {} images {} text {} pattern {}", ls.len(), ls.iter().map(|l| l.quads.len()).sum::<usize>(), ls.iter().map(|l| l.primitives.len()).sum::<usize>(), ls.iter().map(|l| l.images.len()).sum::<usize>(), ls.iter().map(|l| l.text.len()).sum::<usize>(), self.app.pattern);
        let at = Instant::now(); for _ in 0..3 { self.r.draw(&mut self.px.as_mut(), &mut self.mask, &self.vp, &[full], Color::BLACK); }
        println!("  one full repaint {:?}", at.elapsed() / 3);
    }
    fn png(&self, name: &str) {
        let mut p = self.px.clone();
        for c in p.data_mut().chunks_exact_mut(4) { c.swap(0, 2); }
        if let Ok(dir) = std::env::var("BENCH_PNG") { p.save_png(format!("{dir}/{name}.png")).unwrap(); }
    }
}
fn mv(x: f32, y: f32) -> Event { Event::Mouse(mouse::Event::CursorMoved { position: Point::new(x, y) }) }
fn wheel(y: f32) -> Event { Event::Mouse(mouse::Event::WheelScrolled { delta: mouse::ScrollDelta::Lines { x: 0.0, y } }) }

fn chat() -> Bench {
    let mut b = Bench::new(120, 400);
    b.frame(&[]);
    let first = b.app.chats[0].id.clone();
    drop(b.app.open(first));
    b
}
#[test]
fn composer_morph_and_typing_frames() {
    let mut b = Bench::new(4, 4);
    let chat = b.app.chats[0].id.clone();
    drop(b.app.open(chat.clone()));
    b.frame(&[]);
    let t = b.app.thread.as_mut().unwrap();
    t.messages.last_mut().unwrap().text = "I’ll meet you by the station.".into();
    t.motion.capture();
    t.motion.arrive(t.messages.last().unwrap().id.clone(), true, false);
    bubble::STILL.set(Some(0.0));
    b.frame(&[]);
    let start = b.px.data().to_vec();
    b.png("composer-start");
    bubble::STILL.set(Some(0.37));
    b.frame(&[]);
    b.png("composer-mid");
    assert!(start.as_slice() != b.px.data(), "the sent text and bubble move between frames");
    bubble::STILL.set(Some(1.0));
    b.frame(&[]);
    b.png("composer-end");
    drop(b.app.update(Message::Engine(Update::Presence { chat, online: true, typing: true, last_seen: None })));
    b.frame(&[]);
    b.png("peer-typing");
    bubble::STILL.set(None);
}

#[test]
#[ignore = "README screenshots with local Pexels fixtures"]
fn readme_demo() {
    let Ok(dir) = std::env::var("DEMO_IMAGES") else { return };
    let mut b = Bench::new(0,0);
    let me = "919800000000@s.whatsapp.net";
    let group = "120363000000000001@g.us";
    let peers = [
        ("Sunday Hikes",1366919,""),
        ("Maya Chen",774909,""),
        ("Daniel Brooks",220453,"I left the keys with Sam"),
        ("Sofia Torres",415829,"Just sent you the film scans!"),
        ("Karim Shah",2379004,"Court 3 at seven?"),
        ("Nora Ellis",1239291,"We got the apartment!"),
        ("James Lewis",1681010,"The train is running ten minutes late"),
        ("Imani Reed",1181686,"Save me a window seat"),
        ("Alex Morris",91227,"That second take was perfect"),
        ("Ben Park",614810,"Coffee downstairs?"),
        ("Eva Martin",733872,"See you at rehearsal"),
    ];
    let id = |i:usize| if i==0 {group.to_string()} else {format!("9198111100{i:02}@s.whatsapp.net")};
    let mut seq = 10;
    let now = engine::now();
    let mut emit = |v:serde_json::Value| {
        seq+=1;
        b.app.store.apply(seq,&serde_json::from_value(v).unwrap(),now).unwrap();
    };
    for (i,(name,_,text)) in peers.iter().enumerate() {
        let ts = now-60*(i as i64).pow(2)*3;
        emit(serde_json::json!({"event":"contacts","contacts":[{"id":id(i),"name":name}]}));
        emit(serde_json::json!({"event":"chats","chats":[{"id":id(i),"name":name,"ts":ts,"unread":if i==3 {2} else if i==5 {1} else {0},"pinned":i==0}]}));
        if i>1 { emit(serde_json::json!({"event":"messages","origin":"history","messages":[{"id":format!("p{i}"),"chat":id(i),"sender":id(i),"fromMe":false,"kind":"text","text":text,"ts":ts,"status":4}]})); }
    }
    for (chat,lines) in [(0,vec![
        (1,"Forecast just changed. Clear skies tomorrow!"),(2,"So we’re still doing the ridge trail?"),
        (0,"Yes! Let’s meet by the old station at 7:30."),(0,"The west entrance, by the bakery."),
        (3,"I can drive. Room for three more."),(2,"Can I grab a seat?"),(3,"Of course. I’ll pick you up on the way."),
        (1,"I’m bringing coffee. Who wants some?"),(0,"Me please, black."),(2,"Same here!"),
        (0,"I’ll get pastries from the station."),(1,"Two almond croissants if they have them?"),
        (0,"Deal. See you all in the morning!")]),(1,vec![
        (1,"Do you still have that little film camera?"),(0,"The Olympus? Yes!"),(1,"Bring it on the hike tomorrow?"),
        (1,"The light on the ridge should be lovely."),(0,"Good idea. I’ve got a roll of Portra left."),
        (1,"Remember that foggy morning last spring?"),(0,"When we walked right past the lookout twice?"),
        (1,"That’s the one. Still my favorite photo of us."),(0,"I found the prints when I moved!"),
        (0,"I’ll bring you a copy tomorrow."),(1,"You kept them?"),(0,"Every single one.")])] {
        for (n,(who,text)) in lines.iter().enumerate() {
            let mut m=serde_json::json!({"id":format!("d{chat}-{n}"),"chat":id(chat),"sender":if *who==0 {me.to_string()} else {id(*who)},"fromMe":*who==0,"kind":"text","text":text,"status":4,"ts":now-180*chat as i64-60*(lines.len()-1-n) as i64});
            if n==8 {m["quote"]=serde_json::json!({"id":format!("d{chat}-7"),"sender":id(1),"text":lines[7].1});}
            emit(serde_json::json!({"event":"messages","origin":"history","messages":[m]}));
        }
    }
    emit(serde_json::json!({"event":"mark","chat":group,"id":"d0-2","pinned":true}));
    emit(serde_json::json!({"event":"reaction","chat":group,"id":"d0-10","sender":id(1),"emoji":"❤️"}));
    b.app.load_chats();
    for (i,(_,pic,_)) in peers.iter().enumerate() {
        let path = format!("{dir}/{pic}.jpg");
        let handle=decode_avatar(Path::new(&path)).expect(&path);
        b.app.avatars.known.insert(id(i),path.clone());
        b.app.avatars.handles.insert(path,CachedAvatar{handle,used:0});
    }
    for (i,look,name) in [(0,Look::Dark,"hikes"),(1,Look::Light,"camera")] {
        drop(b.app.update(Message::Look(look)));
        drop(b.app.open(id(i)));
        drop(b.app.update(Message::Engine(Update::Presence{chat:id(1),online:true,typing:i==1,last_seen:None})));
        b.frame(&[]);
        b.frame(&[]);
        b.png(name);
    }
}

/// One notch glides over several frames and ends exactly 60 px away.
#[test]
fn a_wheel_notch_glides_to_its_full_distance() {
    let mut b = chat();
    b.frame(&[mv(900.0, 400.0)]);
    let at = |b: &Bench| b.app.thread_scroll.latest().map_or(0.0, |(top, overflow)| overflow - top);
    b.frame(&[wheel(1.0)]);
    let first = at(&b);
    let mut frames = 1;
    while at(&b) < 59.9 && frames < 200 {
        std::thread::sleep(Duration::from_millis(5));
        b.frame(&[]);
        frames += 1;
    }
    assert!(first > 0.0 && first < 40.0, "{first}");
    assert!((at(&b) - 60.0).abs() < 0.1 && frames > 1, "{} in {frames}", at(&b));
    // Leaving the chat drops what is left.
    b.frame(&[wheel(3.0)]);
    drop(b.app.update(Message::Close));
    assert_eq!(b.app.thread_glide.clone().remaining(), 0.0);
}

/// The separator between list and chat is always drawn, its title bar matches
/// the conversation header, and hovering makes the whole line below the title
/// bar ease into a green glow instead of jumping or lighting the bar.
#[test]
#[cfg(windows)]
fn divider_separator_and_hover_glow() {
    let mut b = Bench::new(12, 6);
    let first = b.app.chats[0].id.clone();
    drop(b.app.open(first));
    b.frame(&[mv(900.0, 400.0)]);
    b.frame(&[]);
    let pixel = |b: &Bench, x: f32, y: f32| -> [u8; 4] {
        let x = ((x * S).floor() as u32).min(W - 1);
        let y = ((y * S).floor() as u32).min(H - 1);
        let i = (y * W + x) as usize * 4;
        b.px.data()[i..i + 4].try_into().unwrap()
    };
    let line_x = view::RAIL_W + b.app.list_width();

    // Above the contact bar and inside the bar share one colour; only the
    // conversation itself is #161717 in the dark palette.
    let title = pixel(&b, 900.0, 16.0);
    let header = pixel(&b, 900.0, 50.0);
    assert_eq!(title, header, "the title bar above a contact continues its background");
    assert_eq!(title, [0x17, 0x17, 0x16, 255]);

    // A thin separator is visible already, starting at the top of the chat.
    let rest = pixel(&b, line_x, 400.0);
    let rest_header = pixel(&b, line_x, 50.0);
    assert!(rest[1] < 80 && rest_header[1] > header[1] + 8, "separator at rest: {rest:?} vs header {header:?} / {rest_header:?}");
    assert_eq!(pixel(&b, line_x, 16.0), title, "the separator stays out of the title bar");

    // Hovering starts the glow on the next frame, part-way rather than at once.
    b.frame(&[mv(line_x + 1.0, 400.0)]);
    let first = pixel(&b, line_x, 400.0);
    assert!(first[1] > rest[1] && first[1] < 120, "first hover frame: {first:?} after {rest:?}");
    let mut last = first;
    for _ in 0..20 {
        std::thread::sleep(Duration::from_millis(20));
        b.frame(&[]);
        let now = pixel(&b, line_x, 400.0);
        assert!(now[1] >= last[1], "the glow eases in monotonically: {last:?} -> {now:?}");
        last = now;
        if now[1] > 165 && now[1] > now[2] + 90 { break; }
    }
    assert!(last[1] > 165 && last[1] > last[2] + 90, "fully glowing separator: {last:?}");

    // The whole line under the title bar glows, but the bar above it does not.
    assert!(pixel(&b, line_x, 50.0)[1] > 165, "the glow reaches the top of the chat");
    assert!(pixel(&b, line_x, 760.0)[1] > 165, "the glow reaches the bottom");
    assert_eq!(pixel(&b, line_x, 16.0), title, "the title bar is not part of the line");

    // Leaving fades the glow out over frames back to the plain separator.
    b.frame(&[mv(900.0, 400.0)]);
    let fade = pixel(&b, line_x, 400.0);
    assert!(fade[1] < last[1] && fade[1] > rest[1], "first fade frame: {fade:?} from {last:?}");
    let mut end = fade;
    for _ in 0..20 {
        std::thread::sleep(Duration::from_millis(20));
        b.frame(&[]);
        end = pixel(&b, line_x, 400.0);
        if end[1] <= rest[1] + 2 { break; }
    }
    assert!(end[1] <= rest[1] + 2, "separator returns to rest: {end:?} vs {rest:?}");
}

/// Mentions render in the link colour with their names, and a pinned message
/// appears both as a system notice and in the bar under the header.
#[test]
fn mentions_and_pinned_messages_render_with_names_and_a_bar() {
    let mut b = Bench::new(12, 6);
    let chat = b.app.chats[0].id.clone();
    let peer = b.app.chats[1].id.clone();
    let mut seq = 20_000;
    let mut apply = |b: &mut Bench, raw: String| {
        seq += 1;
        b.app.store.apply(seq, &serde_json::from_str(&raw).unwrap(), 1_760_000_000).unwrap();
    };
    apply(&mut b, format!(
        r#"{{"event":"messages","origin":"live","messages":[{{"id":"mention-1","chat":"{chat}","sender":"{peer}","fromMe":false,"ts":1760100100,"kind":"text","text":"@12345 @67890 PR reviewed","status":3,"mentions":[{{"id":"{peer}","user":"12345"}},{{"id":"{chat}","user":"67890"}}]}}]}}"#
    ));
    apply(&mut b, format!(
        r#"{{"event":"messages","origin":"live","messages":[{{"id":"pin-sys","chat":"{chat}","sender":"{peer}","fromMe":false,"ts":1760100101,"kind":"system","text":"pinned a message.","status":3}}]}}"#
    ));
    apply(&mut b, format!(r#"{{"event":"mark","chat":"{chat}","id":"mention-1","pinned":true}}"#));
    b.app.chats = b.app.store.chats(1_760_000_000).unwrap();
    drop(b.app.open(chat.clone()));
    b.frame(&[mv(900.0, 400.0)]);
    b.frame(&[]);
    b.png("mentions-pin");
    let t = b.app.thread.as_ref().unwrap();
    assert_eq!(t.pins.len(), 1);
    assert_eq!((t.pins[0].sender.as_str(), t.pins[0].mentions[0].name.as_str()), ("Person number 1", "Person number 1"));
    assert!(t.messages.iter().any(|m| m.kind == "system" && m.text == "pinned a message."));
}

/// A touchpad moves the chat at once and leaves nothing to glide afterwards.
#[test]
fn a_touchpad_scrolls_directly_and_stops_with_the_fingers() {
    let mut b = chat();
    b.frame(&[mv(900.0, 400.0)]);
    let at = |b: &Bench| b.app.thread_scroll.latest().map_or(0.0, |(top, overflow)| overflow - top);
    // A whole notch in the middle of a swipe is still the touchpad.
    b.frame(&[wheel(0.25), wheel(0.5), wheel(1.0), wheel(0.25)]);
    let stopped = at(&b);
    assert!((stopped - 120.0).abs() < 0.1, "{stopped}");
    for _ in 0..5 {
        std::thread::sleep(Duration::from_millis(5));
        b.frame(&[]);
    }
    assert_eq!(at(&b), stopped);
    assert_eq!(b.app.thread_glide.remaining(), 0.0);
}

/// Repainting only what changed must leave the same picture as repainting
/// everything, also under shadows and after a popup closes.
#[test]
fn partial_repaints_match_a_full_one() {
    let mut b = chat();
    let check = |b: &mut Bench, what: &str| {
        let mut whole = tiny_skia::Pixmap::new(W, H).unwrap();
        let mut mask = tiny_skia::Mask::new(W, H).unwrap();
        b.r.draw(&mut whole.as_mut(), &mut mask, &b.vp, &[Rectangle::with_size(b.vp.logical_size())], Color::BLACK);
        let off = whole.data().iter().zip(b.px.data()).filter(|(a, b)| a.abs_diff(**b) > 3).count();
        assert_eq!(off, 0, "{what}");
    };
    b.frame(&[mv(5.0, 400.0)]);
    let id = b.app.thread.as_ref().unwrap().messages.last().unwrap().id.clone();
    b.app.pointer.set(Point::new(900.0, 300.0));
    drop(b.app.update(Message::Menu(Some(Menu::Message(id)))));
    b.frame(&[]);
    check(&mut b, "menu open");
    for i in 0..30 {
        b.frame(&[mv(960.0, 250.0 + i as f32 * 11.0)]);
    }
    check(&mut b, "hovered the menu");
    drop(b.app.update(Message::Menu(None)));
    b.frame(&[mv(5.0, 400.0)]);
    check(&mut b, "menu closed");
    b.frame(&[mv(900.0, 400.0), wheel(1.0)]);
    for i in 0..10 {
        b.frame(&[mv(200.0, 200.0 + i as f32 * 40.0)]);
    }
    check(&mut b, "scrolled and hovered the list");
}

/// Scrolling ends soon after the wheel does, without a trickle of pixels.
#[test]
fn a_glide_ends_promptly_and_never_crawls() {
    let glide = view::Glide::default();
    glide.push(5.0);
    let (start, frame) = (Instant::now(), Duration::from_micros(6060));
    let (mut moved, mut n) = (0.0, 0);
    loop {
        let (by, more) = glide.step(start + frame * n);
        if !more { break }
        moved += by;
        n += 1;
        assert!(by >= 4.0 || (moved - 300.0).abs() < 0.01, "crawled {by} px in frame {n}");
    }
    assert!((moved - 300.0).abs() < 0.01 && frame * n < Duration::from_millis(170), "{moved} px in {n} frames");
}

#[test]
#[ignore = "bench"]
fn split() {
    let mut b = chat();
    b.frame(&[mv(900.0, 400.0)]);
    b.split("chat open");
    b.app.pattern = false; b.frame(&[wheel(0.5)]); b.split("no wallpaper"); 
    b.run("scroll, no wallpaper", 12, |_| vec![wheel(1.0)]);
    b.app.pattern = true; b.frame(&[wheel(0.5)]);
    b.run("scroll, wallpaper", 12, |_| vec![wheel(1.0)]);
    b.app.thread = None; b.frame(&[mv(5.0, 400.0)]); b.split("list only");
}
#[test]
#[ignore = "bench"]
fn frames() {
    let mut b = Bench::new(300, 400);
    b.frame(&[]);
    let first = b.app.chats[0].id.clone();
    b.frame(&[mv(5.0, 400.0)]);
    b.run("list hover", 120, |i| vec![mv(200.0, 170.0 + (i as f32 * 4.7) % 600.0)]);
    b.run("list scroll", 120, |i| vec![wheel(if i < 90 { -1.0 } else { 1.0 })]);
    let at = Instant::now(); drop(b.app.open(first)); println!("open(): {:?}", at.elapsed());
    b.run("open chat, first frame", 1, |_| vec![mv(5.0, 400.0)]);
    std::thread::sleep(Duration::from_millis(600)); b.frame(&[]);
    b.run("idle", 20, |_| vec![mv(5.0, 401.0)]);
    b.run("list hover, chat open", 120, |i| vec![mv(200.0, 170.0 + (i as f32 * 4.7) % 600.0)]);
    b.png("listhover");
    b.run("list scroll, chat open", 120, |i| vec![wheel(if i < 90 { -1.0 } else { 1.0 })]);
    b.run("thread hover", 120, |i| vec![mv(900.0, 100.0 + (i as f32 * 4.7) % 550.0)]);
    b.png("threadhover");
    b.run("thread scroll up", 60, |_| vec![wheel(1.0)]);
    b.png("threadscroll");
    b.run("thread scroll far", 200, |_| vec![wheel(2.0)]);
    println!("loaded {}", b.app.thread.as_ref().unwrap().messages.len());
    b.run("deep thread scroll", 60, |i| vec![wheel(if i % 20 < 10 { -1.0 } else { 1.0 })]);
    b.frame(&[mv(900.0, 772.0)]);
    b.frame(&[Event::Mouse(mouse::Event::ButtonPressed(mouse::Button::Left)), Event::Mouse(mouse::Event::ButtonReleased(mouse::Button::Left))]);
    b.run("typing", 40, |_| vec![Event::Keyboard(keyboard::Event::KeyPressed { key: keyboard::Key::Character("a".into()), modified_key: keyboard::Key::Character("a".into()), physical_key: keyboard::key::Physical::Code(keyboard::key::Code::KeyA), location: keyboard::Location::Standard, modifiers: keyboard::Modifiers::empty(), text: Some("a".into()), repeat: false })]);
    b.png("typing");
}

/// Renders the states worth comparing with the design into `BENCH_PNG`.
#[test]
#[ignore = "pictures"]
fn shots() {
    for look in ["dark", "light"] {
        let mut b = Bench::new(12, 6);
        let g = "120363000000000001@g.us";
        let me = "919800000000@s.whatsapp.net";
        let (ann, ravi) = ("919811111111@s.whatsapp.net", "919822222222@s.whatsapp.net");
        let mut seq = 9_000;
        let mut ev = |j: String| { seq += 1; b.app.store.apply(seq, &serde_json::from_str(&j).unwrap(), 0).unwrap(); };
        ev(format!(r#"{{"event":"contacts","contacts":[{{"id":"{ann}","name":"Ananya Mehta"}},{{"id":"{ravi}","notify":"Ravi"}}]}}"#));
        ev(format!(r#"{{"event":"chats","chats":[{{"id":"{g}","ts":1760100000,"unread":0,"pinned":true,"mutedUntil":-1,"name":"Weekend football and other very long plans"}}]}}"#));
        let mut n = 0;
        for (who, own, text, extra) in [
            (ann, false, "Hai", ""),
            (me, true, "k", ""),
            (me, true, "Rain all morning, so bring a jacket", ""),
            (ravi, false, "Anyone for a match on Sunday? We need at least ten people and a ball that is not flat", ""),
            (ravi, false, "https://example.com/a/very/long/address/that/has/no/spaces/at/all/and/keeps/going/for/quite/some/time/until/it/wraps/around", ""),
            (me, true, "Count me in", r#","quote":{"id":"s3","sender":"919822222222@s.whatsapp.net","text":"Anyone for a match on Sunday? We need at least ten people and a ball that is not flat"}"#),
            (ann, false, "Same", r#","quote":{"id":"s5","sender":"919800000000@s.whatsapp.net","text":"Count me in"}"#),
            (ravi, false, "Match moved to 5 pm, pass it on", r#","forwarded":1"#),
            (ravi, false, "", r#","kind":"viewOnce""#),
            (ann, false, "Lovely!", ""),
            (ann, false, "Great initiative", ""),
            (me, true, "Oh achha", ""),
            (me, true, "Chalo thik hai", r#","forwarded":6"#),
            (me, true, "ÃƒÂ Ã‚Â¤Ã‚Â¨ÃƒÂ Ã‚Â¤Ã‚Â®ÃƒÂ Ã‚Â¤Ã‚Â¸ÃƒÂ Ã‚Â¥Ã‚ÂÃƒÂ Ã‚Â¤Ã‚Â¤ÃƒÂ Ã‚Â¥Ã¢â‚¬Â¡ ÃƒÂ Ã‚Â¤Ã‚Â¦ÃƒÂ Ã‚Â¥Ã‚ÂÃƒÂ Ã‚Â¤Ã‚Â¨ÃƒÂ Ã‚Â¤Ã‚Â¿ÃƒÂ Ã‚Â¤Ã‚Â¯ÃƒÂ Ã‚Â¤Ã‚Â¾ ÃƒÂ°Ã…Â¸Ã…Â½Ã¢â‚¬Å¾", ""),
        ] {
            let extra = if extra.contains("kind") { extra.to_owned() } else { format!(r#"{extra},"kind":"text""#) };
            ev(format!(r#"{{"event":"messages","origin":"history","messages":[{{"id":"s{n}","chat":"{g}","sender":"{who}","fromMe":{own},"ts":{},"text":"{text}","status":4{extra}}}]}}"#, 1_760_099_000 + n * 60));
            n += 1;
        }
        for (id, e) in [("s5", "ÃƒÂ°Ã…Â¸Ã¢â‚¬ËœÃ‚Â"), ("s0", "ÃƒÂ°Ã…Â¸Ã‹Å“Ã¢â‚¬Å¡")] { ev(format!(r#"{{"event":"reaction","chat":"{g}","id":"{id}","sender":"{ravi}","emoji":"{e}"}}"#)); }
        ev(format!(r#"{{"event":"mark","chat":"{g}","id":"s2","starred":true}}"#));
        ev(format!(r#"{{"event":"mark","chat":"{g}","id":"s2","pinned":true}}"#));
        b.app.store.set_meta("look", look).unwrap();
        b.app.chats = b.app.store.chats(0).unwrap();
        drop(b.app.update(Message::Look(if look == "dark" { Look::Dark } else { Look::Light })));
        drop(b.app.open(g.into()));
        b.frame(&[mv(5.0, 400.0)]);
        b.frame(&[]);
        b.png(&format!("{look}-1-chat"));
        b.frame(&[mv(560.0, 350.0)]);
        b.png(&format!("{look}-2-hover"));
        let press = |button| [Event::Mouse(mouse::Event::ButtonPressed(button)), Event::Mouse(mouse::Event::ButtonReleased(button))];
        b.frame(&[mv(560.0, 351.0)]);
        b.frame(&press(mouse::Button::Right));
        b.frame(&[mv(561.0, 351.0)]);
        b.png(&format!("{look}-3-menu"));
        drop(b.app.update(Message::Reply("s3".into())));
        b.app.link = Link::Offline; b.app.notice = Notice::Offline;
        b.frame(&[mv(200.0, 300.0)]);
        b.png(&format!("{look}-4-reply"));
        drop(b.app.update(Message::Menu(Some(Menu::Forward(vec!["s3".into()])))));
        b.frame(&[mv(5.0, 300.0)]);
        b.png(&format!("{look}-5-forward"));
        b.app.link = Link::Open; b.app.notice = Notice::None;
        drop(b.app.update(Message::Unreply));
        for (n, menu) in [("8-thread", Menu::Thread), ("9-info", Menu::Info), ("10-vanish", Menu::Disappearing), ("11-delete", Menu::Sure { chat: "1@s.whatsapp.net".into(), what: Sure::Clear })] {
            drop(b.app.update(Message::Menu(Some(menu))));
            if n == "8-thread" { drop(b.app.update(Message::MoreReactions)); }
            b.frame(&[mv(5.0, 300.0)]);
            b.png(&format!("{look}-{n}"));
        }
        drop(b.app.update(Message::Menu(Some(Menu::Find))));
        drop(b.app.update(Message::Find("match".into())));
        b.frame(&[mv(5.0, 300.0)]);
        b.png(&format!("{look}-12-find"));
        drop(b.app.update(Message::Menu(None)));
        drop(b.app.update(Message::Select(true)));
        for id in ["s3", "s5"] { drop(b.app.update(Message::Tick(id.into()))); }
        b.frame(&[mv(5.0, 300.0)]);
        b.png(&format!("{look}-13-select"));
        drop(b.app.update(Message::Select(false)));
        b.app.side.account = Some(crate::engine::Account { name: "Asha Rao".into(), username: Some("asha".into()), about: "At the beach".into(), timer: 0, privacy: [("last", "contacts"), ("online", "all"), ("profile", "all"), ("status", "contact_blacklist"), ("readreceipts", "all"), ("groupadd", "contacts"), ("calladd", "all")].map(|(k, v)| (k.to_owned(), v.to_owned())).into() });
        for (n, screen) in [("18-you", Screen::You(Page::Home)), ("19-profile", Screen::You(Page::Profile)), ("20-privacy", Screen::You(Page::Privacy)), ("21-choose", Screen::You(Page::Choose("last"))), ("22-chats", Screen::You(Page::Chats)), ("23-starred", Screen::Starred), ("24-group", Screen::NewGroup), ("25-lock", Screen::You(Page::Lock))] {
            drop(b.app.update(Message::Go(screen)));
            b.frame(&[mv(5.0, 300.0)]);
            b.png(&format!("{look}-{n}"));
        }
        let _ = b.app.go(Screen::You(Page::Home));
        for (n, at) in [("29-slide", 0.05), ("30-slid", 0.12)] {
            let _ = b.app.go(Screen::You(Page::Home));
            let _ = b.app.go(Screen::You(Page::Privacy));
            bubble::STILL.set(Some(at));
            b.frame(&[mv(5.0, 300.0)]);
            b.png(&format!("{look}-{n}"));
        }
        let _ = b.app.go(Screen::Chats);
        let _ = b.app.go(Screen::Starred);
        b.frame(&[mv(5.0, 300.0)]);
        b.png(&format!("{look}-31-cover"));
        bubble::STILL.set(None);
        let _ = b.app.update(Message::Turned);
        let _ = b.app.go(Screen::You(Page::Profile));
        let me = b.app.side.me.clone().unwrap();
        b.app.avatars.known.insert(me.clone(), "none.jpg".into());
        b.app.pointer.set(Point::new(300.0, 190.0));
        drop(b.app.update(Message::Menu(Some(Menu::OwnPhoto))));
        b.frame(&[mv(280.0, 170.0)]);
        b.png(&format!("{look}-32-photomenu"));
        drop(b.app.update(Message::Panel(Do::View(me.clone(), Point::new(240.0, 132.0)))));
        let px = (0..400 * 400).flat_map(|i| [(i % 400 / 2) as u8, (i / 800) as u8, 120, 255]).collect::<Vec<u8>>();
        drop(b.app.update(Message::Panel(Do::Viewed(me, true, Some(image::Handle::from_rgba(400, 400, px))))));
        for (n, at) in [("33-grow", Some(0.04)), ("34-photo", None)] {
            bubble::STILL.set(at);
            b.frame(&[mv(5.0, 300.0)]);
            b.png(&format!("{look}-{n}"));
        }
        drop(b.app.update(Message::Menu(None)));
        drop(b.app.update(Message::Closed));
        drop(b.app.update(Message::Go(Screen::Chats)));
        drop(b.app.update(Message::Search("match".into())));
        let hits = crate::store::search(&b.app.store.path().unwrap(), "match").unwrap();
        drop(b.app.update(Message::Panel(Do::Searched("match".into(), hits))));
        b.frame(&[mv(5.0, 300.0)]);
        b.png(&format!("{look}-26-search"));
        drop(b.app.update(Message::Search(String::new())));
        b.app.pointer.set(Point::new(330.0, 70.0));
        drop(b.app.update(Message::Menu(Some(Menu::App))));
        b.frame(&[mv(5.0, 300.0)]);
        b.png(&format!("{look}-27-app"));
        drop(b.app.update(Message::Menu(None)));
        drop(b.app.update(Message::Panel(Do::Select(true))));
        drop(b.app.update(Message::Panel(Do::Tick(g.into()))));
        b.frame(&[mv(5.0, 300.0)]);
        b.png(&format!("{look}-28-pick"));
        drop(b.app.update(Message::Panel(Do::Select(false))));
        let mut n = 0;
        for (album, count) in [("p2", 2), ("p6", 6)] {
            let mut list = vec![format!(r#"{{"id":"{album}","chat":"{g}","sender":"{ann}","fromMe":false,"ts":{},"text":"","status":4,"kind":"album"}}"#, 1_760_099_900 + n)];
            for i in 0..count {
                n += 1;
                list.push(format!(r#"{{"id":"{album}-{i}","chat":"{g}","sender":"{ann}","fromMe":false,"ts":{},"text":"","status":4,"kind":"{}","album":"{album}","media":{{"width":900,"height":1600,"seconds":75}}}}"#, 1_760_099_900 + n, if i == 2 { "video" } else { "image" }));
            }
            n += 1;
            let event = format!(r#"{{"event":"messages","origin":"history","messages":[{}]}}"#, list.join(","));
            b.app.store.apply(20_000 + n, &serde_json::from_str(&event).unwrap(), 0).unwrap();
        }
        b.app.store.apply(21_000, &serde_json::from_str(&format!(r#"{{"event":"reaction","chat":"{g}","id":"p2","sender":"{ravi}","emoji":"ÃƒÂ¢Ã‚ÂÃ‚Â¤ÃƒÂ¯Ã‚Â¸Ã‚Â"}}"#)).unwrap(), 0).unwrap();
        drop(b.app.open(g.into()));
        for (i, id) in ["p2-0", "p2-1", "p6-0", "p6-1", "p6-3"].into_iter().enumerate() {
            let px = (0..300 * 500).flat_map(|k: usize| [(k / 300 / 2) as u8, (i * 50) as u8, (k % 300 / 2) as u8, 255]).collect::<Vec<u8>>();
            b.app.thread.as_mut().unwrap().pictures.insert(id.into(), image::Handle::from_rgba(300, 500, px));
        }
        assert_eq!(b.app.together("p6-1").len(), 6);
        assert_eq!(b.app.react_to("p2-1"), "p2");
        b.frame(&[mv(5.0, 300.0)]);
        b.frame(&[]);
        b.png(&format!("{look}-14-album"));
        // Photos and videos on their own, a link, reactions and the emoji picker.
        let link = r#""text":"App updated, check https://github.com/dak/docs/MOBILE-API.md for the updated documentation.","kind":"text","link":{"url":"https://github.com/dak/docs/MOBILE-API.md","title":"github.com"}"#;
        let list: Vec<String> = [
            (false, r#""text":"","kind":"video","media":{"width":720,"height":1280,"seconds":42,"size":4000000}"#),
            (false, r#""text":"","kind":"image","media":{"width":720,"height":1280,"size":648000}"#),
            (true, r#""text":"From the terrace","kind":"image","media":{"width":1600,"height":900}"#),
            (true, link),
        ].iter().enumerate().map(|(i, (own, rest))| format!(r#"{{"id":"q{i}","chat":"{g}","sender":"{ann}","fromMe":{own},"ts":{},"status":4,{rest}}}"#, 1_760_103_000 + i)).collect();
        b.app.store.apply(22_000, &serde_json::from_str(&format!(r#"{{"event":"messages","origin":"history","messages":[{}]}}"#, list.join(","))).unwrap(), 0).unwrap();
        for (n, (id, e)) in [("q0", "ÃƒÂ¢Ã‚ÂÃ‚Â¤ÃƒÂ¯Ã‚Â¸Ã‚Â"), ("q2", "ÃƒÂ°Ã…Â¸Ã‹Å“Ã¢â‚¬Å¡"), ("q3", "ÃƒÂ°Ã…Â¸Ã¢â‚¬ËœÃ‚Â")].into_iter().enumerate() {
            b.app.store.apply(22_001 + n as i64, &serde_json::from_str(&format!(r#"{{"event":"reaction","chat":"{g}","id":"{id}","sender":"{ravi}","emoji":"{e}"}}"#)).unwrap(), 0).unwrap();
        }
        drop(b.app.open(g.into()));
        let px = (0..320 * 180).flat_map(|k: usize| [(k / 320) as u8, 120, (k % 320 / 2) as u8, 255]).collect::<Vec<u8>>();
        b.app.thread.as_mut().unwrap().pictures.insert("q2".into(), image::Handle::from_rgba(320, 180, px));
        b.frame(&[mv(5.0, 300.0)]);
        b.frame(&[]);
        b.png(&format!("{look}-15-media"));
        // Formatted words, a voice message, who read it, and what floats above the message bar.
        let wave = { use base64::Engine; base64::engine::general_purpose::STANDARD.encode((0..64u32).map(|i| (15 + i * 37 % 80) as u8).collect::<Vec<u8>>()) };
        let list: Vec<String> = [
            (false, r#""kind":"text","text":"*Bold*, _italic_, ~struck~, *_both_* and `code` in one line"}"#.to_owned()),
            (false, r#""kind":"text","text":"Plan for *Saturday*:\n- Pick up the cake\n- Call the _venue_\n1. Doors at 6\n2. Music at 7\n> Bring cash\n> and an umbrella\nSee you there"}"#.to_owned()),
            (true, r#""kind":"text","text":"```\nlet total = 3;\nprint(total)\n```"}"#.to_owned()),
            (false, format!(r#""kind":"voice","text":"","media":{{"seconds":42,"waveform":"{wave}"}}}}"#)),
            (true, format!(r#""kind":"voice","text":"","media":{{"seconds":7,"waveform":"{wave}"}}}}"#)),
            (true, r#""kind":"text","text":"Shall we meet at *six*?"}"#.to_owned()),
        ].iter().enumerate().map(|(i, (own, rest))| format!(r#"{{"id":"f{i}","chat":"{g}","sender":"{}","fromMe":{own},"ts":{},"status":3,{rest}"#, if *own { "me" } else { ann }, 1_760_104_000 + i)).collect();
        b.app.store.apply(23_000, &serde_json::from_str(&format!(r#"{{"event":"messages","origin":"history","messages":[{}]}}"#, list.join(","))).unwrap(), 0).unwrap();
        b.app.store.apply(23_001, &serde_json::from_str(&format!(r#"{{"event":"receipts","updates":[{{"chat":"{g}","id":"f5","person":"{ann}","delivered":1760104010,"read":1760104100}},{{"chat":"{g}","id":"f5","person":"{ravi}","delivered":1760104020}}]}}"#)).unwrap(), 0).unwrap();
        drop(b.app.open(g.into()));
        b.frame(&[mv(5.0, 300.0)]);
        b.frame(&[]);
        b.png(&format!("{look}-30-format"));
        drop(b.app.update(Message::Info(Some("f5".into()))));
        b.app.draft = text_editor::Content::with_text(":laugh");
        b.app.draft.perform(text_editor::Action::Move(text_editor::Motion::DocumentEnd));
        b.app.suggest_emoji(false);
        b.frame(&[]);
        b.frame(&[]);
        b.png(&format!("{look}-31-info"));
        b.app.composer.emoji.clear();
        b.app.draft = text_editor::Content::with_text("Some chosen words");
        b.app.draft.perform(text_editor::Action::SelectAll);
        drop(b.app.update(Message::Info(None)));
        b.frame(&[]);
        b.frame(&[]);
        b.png(&format!("{look}-32-formatbar"));
        b.app.draft = text_editor::Content::new();
        drop(b.app.update(Message::Menu(Some(Menu::React("q3".into())))));
        b.app.menu_at = Point::new(700.0, 400.0);
        drop(b.app.update(Message::MoreReactions));
        b.frame(&[mv(5.0, 300.0)]);
        b.frame(&[]);
        b.png(&format!("{look}-16-picker"));
        drop(b.app.update(Message::Menu(Some(Menu::Reactions("q3".into())))));
        b.app.menu_at = Point::new(900.0, 500.0);
        b.frame(&[mv(5.0, 300.0)]);
        b.png(&format!("{look}-17-reactions"));
        drop(b.app.update(Message::Menu(None)));
        drop(b.app.update(Message::Select(false)));
        // As long as the codes WhatsApp sends.
        b.app.qr = super::qr_image(&"2@Dak/test+code=".repeat(15));
        b.app.linked = false;
        b.app.link = Link::Pairing;
        b.app.notice = Notice::None;
        b.frame(&[mv(5.0, 300.0)]);
        b.png(&format!("{look}-6-link"));
        b.app.by_phone = true;
        b.frame(&[]);
        b.png(&format!("{look}-7-phone"));
    }
}
