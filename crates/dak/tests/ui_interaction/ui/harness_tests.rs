//! End-to-end interactions driven through the real iced widget tree.
//!
//! Coordinates are never hard-coded: labels are found through iced's layout
//! operation and clicked at their laid-out positions. The only derived point is
//! the round jump-to-latest button (bottom-right of the thread viewport), which
//! has no text; it is computed from the live thread scrollable bounds.

use super::*;

fn assert_close(actual: f32, expected: f32, tolerance: f32, what: &str) {
    assert!(
        (actual - expected).abs() <= tolerance,
        "{what}: expected {expected:.2} ± {tolerance:.2}, got {actual:.2}"
    );
}

fn take_matching<T>(items: Vec<T>, pred: impl Fn(&T) -> bool) -> (Vec<T>, Vec<T>) {
    items.into_iter().partition(|item| pred(item))
}

#[test]
fn boots_linked_offline_with_synthetic_chats() {
    let mut h = Harness::new();

    // Two chats have unread messages (1 + 2), so the window title says (2).
    assert_eq!(h.title(), "(2) whats-rs");
    assert!(h.has_text("whats-rs", Scope::Window) && h.has_text("Unofficial client", Scope::Window) && !h.has_text("WhatsApp", Scope::Window));
    assert!(h.thread_chat().is_none(), "no chat should be open at boot");
    assert!(h.has_text("Aarav Short", Scope::List));
    assert!(h.has_text("Meera Long", Scope::List));
    assert!(h.has_text("Kiran Unread", Scope::List));
    // Starting up is not an outage: nothing is said at first.
    assert!(!h.has_text("No connection", Scope::Window) && !h.has_text("Connecting…", Scope::Window));
    let outage = h.app().outage;
    h.system(Message::StillDown { outage, notice: Notice::Connecting });
    assert!(h.has_text("Connecting…", Scope::Window));
    h.system(Message::StillDown { outage: outage + 1, notice: Notice::Offline });
    assert!(!h.has_text("No connection", Scope::Window), "a timer from another outage is ignored");
    h.system(Message::StillDown { outage, notice: Notice::Offline });
    assert!(h.has_text("No connection", Scope::Window) && h.has_text("Retry", Scope::Window));
    assert!(h.has_text("short message 4", Scope::List));
    assert!(h.has_text("long message 180", Scope::List));
}

#[test]
fn opens_short_chat_focuses_composer_and_sends_a_message() {
    let mut h = Harness::new();
    h.click_text("Aarav Short", Scope::List);

    assert_eq!(h.thread_chat(), Some(SHORT_ID), "{}", h.diagnostics());
    assert_eq!(h.thread_len(), SHORT_TOTAL);
    assert_eq!(h.thread_limit(), PAGE);
    assert!(h.focused(COMPOSER), "opening a chat must focus the composer");
    assert!(h.has_text("short message 1", Scope::Thread));
    assert!(h.has_text("short message 4", Scope::Thread));
    assert!(!h.has_text("long message 180", Scope::Thread));
    assert_eq!(h.title(), "(2) whats-rs", "the other chats' unread counts are still in the title");

    let commands = h.take_commands();
    let (reads, rest) = take_matching(commands, |c| matches!(c, Command::Read { chat } if chat == SHORT_ID));
    assert_eq!(reads.len(), 1, "opening a focused chat asks the engine to mark it read");
    assert!(rest.is_empty(), "unexpected commands on open: {rest:?}");

    // Real text-editor key events, then Enter to submit.
    h.type_text("hello from short");
    assert_eq!(h.composer_text(), "hello from short");
    h.press_enter();
    assert_eq!(h.composer_text(), "", "sending clears the composer");

    let commands = h.take_commands();
    let (sends, rest) = take_matching(commands, |c| {
        matches!(c, Command::Send { chat, text, quote: None, .. } if chat == SHORT_ID && text == "hello from short")
    });
    assert_eq!(sends.len(), 1, "Enter should send the typed text to the open chat");
    // Typing was announced, then stopped when the message was sent.
    assert!(
        rest.iter().all(|c| matches!(c, Command::Typing { chat, .. } if chat == SHORT_ID)),
        "unexpected commands after submit: {rest:?}"
    );
    assert!(
        rest.iter().any(|c| matches!(c, Command::Typing { active: true, .. })),
        "typing should have been announced: {rest:?}"
    );
    assert!(
        rest.iter().any(|c| matches!(c, Command::Typing { active: false, .. })),
        "sending must end the typing status: {rest:?}"
    );
}

#[test]
fn switches_between_long_and_short_chats_with_drafts_and_fresh_scroll() {
    let mut h = Harness::new();

    h.click_text("Meera Long", Scope::List);
    assert_eq!(h.thread_chat(), Some(LONG_ID), "{}", h.diagnostics());
    assert_eq!(h.thread_len(), PAGE, "a long chat opens with its newest page");
    assert_eq!(h.thread_limit(), PAGE);
    assert!(h.has_text("long message 180", Scope::Thread));
    assert!(!h.has_text("long message 001", Scope::Thread));
    let sv = h.thread_scroll().expect("thread scroll state");
    assert!(!sv.show_jump && sv.following && sv.gap <= 0.5, "{sv:?}");
    let view = h.thread_scrollable();
    assert_close(view.translation.y, view.overflow().y, 1.0, "long chat opens pinned at newest");
    assert!(h.focused(COMPOSER));

    // Type an unsent draft in the long chat.
    h.type_text("unsent long draft");
    assert_eq!(h.composer_text(), "unsent long draft");

    // Scroll the long chat far up (loads an older page and offers jump).
    h.wheel(view::THREAD, 400.0, 0.0);
    assert!(h.thread_len() > PAGE, "wheel to the top should paginate");
    assert!(h.thread_scroll().unwrap().show_jump);
    assert!(!h.has_text("long message 180", Scope::Thread));

    // Switch to the short chat: different messages, no leaked draft, and a
    // fresh page.
    h.click_text("Aarav Short", Scope::List);
    assert_eq!(h.thread_chat(), Some(SHORT_ID), "{}", h.diagnostics());
    assert_eq!(h.thread_len(), SHORT_TOTAL);
    assert_eq!(h.composer_text(), "", "a draft must not leak to another chat");
    assert!(h.has_text("short message 1", Scope::Thread));
    assert!(!h.has_text("long message 180", Scope::Thread));
    assert!(h.focused(COMPOSER), "switching chats must focus the composer again");
    assert!(!h.thread_scroll().unwrap().show_jump);

    // Back to the long chat: draft restored, newest page re-loaded at bottom.
    h.click_text("Meera Long", Scope::List);
    assert_eq!(h.thread_chat(), Some(LONG_ID), "{}", h.diagnostics());
    assert_eq!(h.composer_text(), "unsent long draft");
    assert_eq!(h.thread_len(), PAGE, "re-opening resets the loaded window");
    assert!(!h.has_text("long message 061", Scope::Thread));
    assert!(h.has_text("long message 180", Scope::Thread), "re-opened chat must show the newest page");
    let view = h.thread_scrollable();
    assert_close(view.translation.y, view.overflow().y, 1.0, "re-opened chat must open pinned at newest");
    let sv = h.thread_scroll().expect("thread scroll state");
    assert!(!sv.show_jump && sv.following && sv.gap <= 0.5, "re-open left above newest: {sv:?}");
}

/// Known product regression this harness found:
/// after opening a long chat, switching to a short chat and switching back,
/// the first wheel-up is swallowed as a "stale" viewport report and snaps back
/// to the newest message. It happens because the fresh `Thread` starts with
/// `settling = true`, but iced's scrollable suppresses `on_scroll` when the
/// viewport is identical to its last report, so `settling` never clears.
#[test]
fn reopened_long_chat_accepts_the_first_wheel_up() {
    let mut h = Harness::new();
    h.click_text("Meera Long", Scope::List);
    assert!(h.has_text("long message 180", Scope::Thread));
    h.click_text("Aarav Short", Scope::List);
    assert_eq!(h.thread_chat(), Some(SHORT_ID));
    h.click_text("Meera Long", Scope::List);
    assert_eq!(h.thread_chat(), Some(LONG_ID));
    assert!(h.has_text("long message 180", Scope::Thread));
    // Iced may omit a passive viewport report. The first real wheel gesture
    // still has to scroll, even if the thread is marked as settling.
    h.wheel(view::THREAD, 400.0, 0.0);
    assert!(h.thread_scroll().unwrap().show_jump, "first wheel up after switching back was swallowed: {}", h.diagnostics());
    assert!(h.thread_len() > PAGE, "first wheel up after switching back should paginate: {}", h.diagnostics());
}

#[test]
fn long_chat_wheel_up_paginates_keeps_position_and_jump_latest_returns() {
    let mut h = Harness::new();
    h.click_text("Meera Long", Scope::List);
    assert_eq!(h.thread_chat(), Some(LONG_ID));
    assert_eq!(h.thread_len(), 60);
    assert_eq!(h.thread_limit(), 60);
    assert_eq!(h.thread_first(), Some("long message 121"));
    assert!(h.has_text("long message 180", Scope::Thread));
    assert!(!h.has_text("long message 121", Scope::Thread));

    let initial = h.thread_scrollable();
    let initial_overflow = initial.overflow().y;
    assert!(initial_overflow > 1000.0, "synthetic long chat should overflow: {initial:?}");
    assert_close(initial.translation.y, initial_overflow, 1.0, "initial bottom");

    // First wheel to the oldest loaded message: loads page 2 and anchors the
    // same visible messages in place.
    h.wheel(view::THREAD, 400.0, 0.0);
    assert_eq!(h.thread_len(), 120, "{}", h.diagnostics());
    assert_eq!(h.thread_limit(), 120);
    assert_eq!(h.thread_first(), Some("long message 061"));
    let sv = h.thread_scroll().expect("scroll state");
    assert!(sv.show_jump, "reading older messages must offer jump-to-latest");
    assert!(!sv.following, "reading older messages must stop following new arrivals");
    assert!(h.has_text("long message 121", Scope::Thread), "{}", h.diagnostics());
    assert!(!h.has_text("long message 101", Scope::Thread), "window jumped instead of anchoring: {}", h.diagnostics());
    assert!(!h.has_text("long message 180", Scope::Thread));
    let after_first = h.thread_scrollable();
    let new_overflow = after_first.overflow().y;
    assert!(new_overflow > initial_overflow + 1000.0);
    // With anchor_bottom, translation = overflow - distance_from_bottom.
    // Keeping the reading position means distance_from_bottom stays equal to
    // the old overflow, so the top edge moves down by the newly prepended height.
    assert_close(
        after_first.translation.y,
        new_overflow - initial_overflow,
        2.0,
        "older page should keep the same messages in view",
    );

    // Second wheel to the top of the now-loaded window loads the final page.
    h.wheel(view::THREAD, 400.0, 0.0);
    assert_eq!(h.thread_len(), LONG_TOTAL, "{}", h.diagnostics());
    assert_eq!(h.thread_limit(), LONG_TOTAL);
    assert_eq!(h.thread_first(), Some("long message 001"));
    assert!(h.thread_scroll().unwrap().show_jump);
    assert!(h.has_text("long message 061", Scope::Thread), "{}", h.diagnostics());
    assert!(!h.has_text("long message 001", Scope::Thread), "window jumped instead of anchoring: {}", h.diagnostics());
    let after_second = h.thread_scrollable();
    assert!(after_second.overflow().y > new_overflow + 1000.0);

    // The floating jump-to-latest button is found from the live thread bounds.
    let jump_point = h.jump_latest_point();
    let thread_bounds = h.thread_scrollable().bounds;
    assert!(thread_bounds.contains(jump_point), "derived jump point must be inside the thread viewport");

    // An ordinary click on the button must reach JumpLatest (not a message).
    h.click_jump_latest();
    assert_eq!(h.thread_chat(), Some(LONG_ID), "jump button must not change chats");
    let sv = h.thread_scroll().expect("scroll state after jump");
    assert!(!sv.show_jump, "jump-to-latest must hide the button: {sv:?}");
    assert!(sv.following, "jump-to-latest must resume following");
    assert_close(sv.gap, 0.0, 1.0, "jump-to-latest must land at the newest message");
    assert!(h.has_text("long message 180", Scope::Thread), "{}", h.diagnostics());
    assert_eq!(h.thread_len(), LONG_TOTAL, "jump must not discard the loaded history");
    let at_bottom = h.thread_scrollable();
    assert_close(at_bottom.translation.y, at_bottom.overflow().y, 1.0, "jump-to-latest visual bottom");
    assert!(!h.has_text("long message 061", Scope::Thread));

    // A short scroll up offers jump again; since all history is loaded it must
    // not paginate. Clicking jump returns to the newest message once more.
    h.wheel(view::THREAD, 8.0, 0.0);
    let sv = h.thread_scroll().expect("scroll state after small wheel");
    assert!(sv.show_jump, "scrolling up should show jump-to-latest: {sv:?}");
    assert!(!sv.following);
    assert_eq!(h.thread_len(), LONG_TOTAL, "no more pages to load");
    assert_eq!(h.thread_limit(), LONG_TOTAL);
    h.click_jump_latest();
    let sv = h.thread_scroll().expect("scroll state after second jump");
    assert!(!sv.show_jump && sv.following, "{sv:?}");
    assert!(h.has_text("long message 180", Scope::Thread));
}

#[test]
fn mark_unread_closes_the_active_thread_to_preserve_the_reminder() {
    let mut h = Harness::new();
    h.click_text("Aarav Short", Scope::List);
    h.take_commands();
    h.right_click_text("Aarav Short", Scope::List);
    h.click_text("Mark unread", Scope::Window);
    assert!(h.thread_chat().is_none());
    assert!(h.take_commands().iter().any(|c| matches!(c, Command::Flag { chat, flag: Flag::Reminder(true) } if chat == SHORT_ID)));
}

#[test]
fn chat_menu_opens_by_right_click_dismisses_without_click_through_and_runs_actions() {
    let mut h = Harness::new();

    // Right-click a chat row: the real mouse_area opens the Chat menu.
    h.right_click_text("Meera Long", Scope::List);
    assert!(
        matches!(&h.app().menu, Some(Menu::Chat { id, .. }) if id == LONG_ID),
        "right-click should open the chat menu: {:?}",
        h.app().menu
    );
    assert!(h.thread_chat().is_none(), "opening a menu must not open the chat");
    for label in ["Pin", "Archive", "Mute for 8 hours", "Mark read"] {
        assert!(h.has_text(label, Scope::Window), "chat menu should show {label:?}");
    }

    // Clicking the avatar area of another row (left of the popup) must hit the
    // full-window dismiss layer, not the chat row underneath.
    let avatar = h.avatar_point("Aarav Short");
    h.click(avatar);
    assert!(h.app().menu.is_none(), "clicking outside should dismiss the menu");
    assert!(h.thread_chat().is_none(), "click-through opened a chat under the dismiss layer");

    // The same point now opens the chat, proving the dismiss test was meaningful.
    h.click(avatar);
    assert_eq!(h.thread_chat(), Some(SHORT_ID), "{}", h.diagnostics());

    // Escape closes an open menu first and leaves the chat open.
    h.right_click_text("Kiran Unread", Scope::List);
    assert!(matches!(h.app().menu, Some(Menu::Chat { .. })));
    h.press_escape();
    assert!(h.app().menu.is_none(), "Escape should dismiss the open menu");
    assert_eq!(h.thread_chat(), Some(SHORT_ID), "Escape dismissed the menu, not the chat");
    h.take_commands();

    // Menu item click: Pin, sent as a Flag command, closes the menu and keeps
    // the chat open.
    h.right_click_text("Aarav Short", Scope::List);
    assert!(h.has_text("Close chat", Scope::Window), "active chat menu should offer Close chat");
    h.click_text("Pin", Scope::Window);
    assert!(h.app().menu.is_none(), "choosing a menu item should close the menu");
    let commands = h.take_commands();
    let (flags, rest) = take_matching(commands, |c| {
        matches!(c, Command::Flag { chat, flag: Flag::Pinned(true) } if chat == SHORT_ID)
    });
    assert_eq!(flags.len(), 1, "Pin should send Command::Flag(Pinned(true)); got {rest:?}");
    assert!(rest.is_empty(), "unexpected commands after Pin: {rest:?}");
    assert_eq!(h.thread_chat(), Some(SHORT_ID));

    // Close chat from the same menu.
    h.right_click_text("Aarav Short", Scope::List);
    h.click_text("Close chat", Scope::Window);
    assert!(h.thread_chat().is_none(), "Close chat should close the thread");
    assert!(h.app().menu.is_none());

    // Message menu via right-click on a real message label.
    h.click_text("Aarav Short", Scope::List);
    h.right_click_text("short message 2", Scope::Thread);
    assert!(
        matches!(&h.app().menu, Some(Menu::Message(id)) if id == "short-002"),
        "right-click a message opens its menu: {:?}",
        h.app().menu
    );
    assert!(h.has_text("Reply", Scope::Window));
    assert!(h.has_text("Copy", Scope::Window));
    assert!(!h.has_text("Mute for 8 hours", Scope::Window), "message menu must not contain chat actions");

    h.click_text("Reply", Scope::Window);
    assert!(h.app().menu.is_none());
    assert!(h.has_reply(), "Reply should set the reply bar");
    h.press_escape();
    assert!(!h.has_reply(), "Escape should clear a pending reply before closing the chat");
    assert_eq!(h.thread_chat(), Some(SHORT_ID), "chat stays open after clearing reply");

    // Copy returns a clipboard task; the harness executes it and we assert the
    // exact message text reached the clipboard.
    h.right_click_text("short message 2", Scope::Thread);
    h.click_text("Copy", Scope::Window);
    assert!(h.app().menu.is_none());
    assert_eq!(h.clipboard_text().as_deref(), Some("short message 2"));
    h.take_commands();

    // Double-clicking beside a message replies to it; on the bubble it does not.
    h.double_click_from_text("short message 2", 0.0);
    assert!(!h.has_reply(), "a double-click on the bubble is not a reply");
    h.click_beside("short message 2");
    assert!(!h.has_reply(), "one click is not a reply");
    h.double_click_beside("short message 2");
    assert!(h.has_reply(), "a double-click beside the message replies to it");
    h.press_escape();
    h.take_commands();

    // Actions on the message reach the engine with this message's id.
    h.right_click_text("short message 2", Scope::Thread);
    h.click_text("Star", Scope::Window);
    h.right_click_text("short message 2", Scope::Thread);
    h.click_text("Pin", Scope::Window);
    h.right_click_text("short message 2", Scope::Thread);
    h.click_text("Delete", Scope::Window);
    assert!(h.has_text("Delete message?", Scope::Window), "deleting asks first");
    h.click_text("Delete for me", Scope::Window);
    assert!(h.app().menu.is_none());
    h.right_click_text("short message 2", Scope::Thread);
    h.click_text("Forward", Scope::Window);
    assert!(h.has_text("Forward to", Scope::Window));
    h.press_escape();
    assert!(h.app().menu.is_none(), "Escape closes the forward picker");
    assert_eq!(h.thread_chat(), Some(SHORT_ID));
    let sent = h.take_commands();
    assert!(sent.iter().any(|c| matches!(c, Command::Star { id, starred: true, .. } if id == "short-002")), "{sent:?}");
    assert!(sent.iter().any(|c| matches!(c, Command::Pin { id, pinned: true, .. } if id == "short-002")), "{sent:?}");
    assert!(sent.iter().any(|c| matches!(c, Command::Remove { id, everyone: false, .. } if id == "short-002")), "{sent:?}");
    assert!(!sent.iter().any(|c| matches!(c, Command::Forward { .. })));
}

#[test]
fn app_menu_settings_search_and_logout_confirmation() {
    let mut h = Harness::new();

    // App menu (opened from the header's icon button in the app; the icon has
    // no text, so the equivalent state transition is injected here).
    h.system(Message::Menu(Some(Menu::App)));
    assert_eq!(h.app().menu, Some(Menu::App));
    for label in ["New group", "Archived", "Starred messages", "Select chats", "Mark all as read", "App lock", "Log out"] {
        assert!(h.has_text(label, Scope::Window), "app menu should show {label:?}");
    }
    h.press_escape();
    assert!(h.app().menu.is_none());

    // Our own page takes the list's place; Escape goes back one page at a time.
    h.system(Message::Go(Screen::You(Page::Home)));
    h.click_text("Chats", Scope::Window);
    assert_eq!(h.app().screen, Screen::You(Page::Chats));
    assert!(h.has_text("System default", Scope::Window));
    h.click_text("Dark", Scope::Window);
    assert_eq!(h.app().look(), Look::Dark);
    h.click_text("Enter is send", Scope::Window);
    assert!(!h.app().side.on("enter_sends"));
    assert_eq!(h.app().store.meta("enter_sends").unwrap().as_deref(), Some("off"));
    h.press_escape();
    assert_eq!(h.app().screen, Screen::You(Page::Home));
    assert!(h.has_text("Keyboard shortcuts", Scope::Window));
    h.press_escape();
    assert_eq!(h.app().screen, Screen::Chats);
    h.take_commands();

    // Logout is a confirmation; Escape and Cancel dismiss it without a command.
    h.system(Message::Menu(Some(Menu::LogOut)));
    assert!(h.has_text("Log out of whats-rs?", Scope::Window));
    assert!(h.has_text("Confirm logout", Scope::Window));
    h.press_escape();
    assert!(h.app().menu.is_none());
    assert!(h.take_commands().is_empty(), "Escape on logout confirmation must not log out");

    h.system(Message::Menu(Some(Menu::LogOut)));
    h.click_text("Cancel", Scope::Window);
    assert!(h.app().menu.is_none());
    assert!(h.take_commands().is_empty(), "Cancel must not log out");

    h.system(Message::Menu(Some(Menu::LogOut)));
    h.click_text("Confirm logout", Scope::Window);
    let commands = h.take_commands();
    assert_eq!(commands.iter().filter(|c| matches!(c, Command::Logout)).count(), 1);
    assert!(h.app().menu.is_none());

    // Ctrl+K / Ctrl+N: jump to Chats, focus the search box, select its text.
    h.press_search_shortcut();
    assert_eq!(h.app().screen, Screen::Chats);
    assert!(h.focused(SEARCH), "search shortcut should focus the search input");
    h.type_text("Meera");
    assert_eq!(h.probe().input(SEARCH).map(|i| i.text.clone()).as_deref(), Some("Meera"));
    assert!(h.has_text("Meera Long", Scope::List));
    assert!(!h.has_text("Aarav Short", Scope::List), "search should filter the chat list");
    h.press_escape();
    assert!(h.has_text("Aarav Short", Scope::List), "Escape clears search before closing a chat");
}

#[test]
fn resize_dismisses_menu_and_keeps_thread_usable_in_narrow_layout() {
    let mut h = Harness::new();
    h.click_text("Meera Long", Scope::List);
    h.right_click_text("Meera Long", Scope::List);
    assert!(matches!(h.app().menu, Some(Menu::Chat { .. })));

    // A window resize dismisses popups (the view would otherwise misplace them).
    h.resize(720.0, 600.0);
    assert!(h.app().menu.is_none(), "resizing should dismiss an open menu");
    assert_eq!(h.thread_chat(), Some(LONG_ID), "resizing keeps the open chat");
    assert!(h.has_text("long message 180", Scope::Thread), "{}", h.diagnostics());
    assert!(h.thread_scrollable().bounds.width > 0.0, "thread viewport stays laid out in narrow layout");

    // In narrow mode the list is hidden; the thread keeps working and jump
    // latest can still be reached from its live bounds.
    h.wheel(view::THREAD, 8.0, 0.0);
    let sv = h.thread_scroll().expect("scroll state");
    assert!(sv.show_jump, "wheel should still scroll the narrow thread: {sv:?}");
    h.click_jump_latest();
    assert!(h.has_text("long message 180", Scope::Thread));
    assert!(!h.thread_scroll().unwrap().show_jump);

    h.resize(1180.0, 760.0);
    assert!(h.has_text("Aarav Short", Scope::List), "chat list returns in wide layout");
    assert_eq!(h.thread_chat(), Some(LONG_ID));
    assert!(h.has_text("long message 180", Scope::Thread));
}

/// The three dots at the end of the chat's header.
fn open_chat_menu(h: &mut Harness) {
    h.click_text("Aarav Short", Scope::List);
    h.take_commands();
    h.click(Point::new(1180.0 - 32.0, super::frame::BAR_H + 25.0));
    assert_eq!(h.app().menu, Some(Menu::Thread));
}

#[test]
fn chat_menu_has_whatsapps_entries_and_asks_before_deleting() {
    let mut h = Harness::new();
    open_chat_menu(&mut h);
    for label in ["Contact info", "Search", "Select messages", "Mute notifications", "Disappearing messages", "Export chat", "Close chat", "Send call link", "Block", "Clear chat", "Delete chat"] {
        assert!(h.has_text(label, Scope::Window), "missing {label:?}");
    }
    h.click_text("Mute notifications", Scope::Window);
    h.click_text("Always", Scope::Window);
    let sent = h.take_commands();
    assert!(matches!(&sent[..], [Command::Flag { chat, flag: Flag::MutedUntil(9_007_199_254_740_991) }] if chat == SHORT_ID), "{sent:?}");

    h.click(Point::new(1180.0 - 32.0, super::frame::BAR_H + 25.0));
    h.click_text("Clear chat", Scope::Window);
    assert!(h.take_commands().is_empty(), "clearing asks first");
    h.click_text("Cancel", Scope::Window);
    assert!(h.take_commands().is_empty());
    h.click(Point::new(1180.0 - 32.0, super::frame::BAR_H + 25.0));
    h.click_text("Delete chat", Scope::Window);
    h.click_text("Delete chat", Scope::Window);
    let sent = h.take_commands();
    assert!(sent.iter().any(|c| matches!(c, Command::DeleteChat { chat } if chat == SHORT_ID)), "{sent:?}");
    assert!(h.thread_chat().is_none());
}

#[test]
fn selecting_messages_acts_on_the_ticked_ones() {
    let mut h = Harness::new();
    open_chat_menu(&mut h);
    h.click_text("Select messages", Scope::Window);
    assert!(h.has_text("0 selected", Scope::Window));
    h.click_text("short message 2", Scope::Thread);
    assert!(h.has_text("1 selected", Scope::Window));
    h.click_text("short message 2", Scope::Thread);
    assert!(h.has_text("0 selected", Scope::Window));
    h.click_text("short message 2", Scope::Thread);
    assert_eq!(h.app().ticked(), ["short-002"]);
    h.press_escape();
    assert!(!h.has_text("1 selected", Scope::Window), "Escape ends selecting");
    assert_eq!(h.thread_chat(), Some(SHORT_ID));
}

#[test]
fn a_typed_name_suggests_emoji_and_enter_takes_one() {
    use iced::keyboard::{Key, Modifiers, key::Named};
    let mut h = Harness::new();
    h.click_text("Aarav Short", Scope::List);
    h.type_text("so :laugh");
    assert_eq!(h.app().composer.emoji[0], "😂");
    assert!(h.has_text("😂", Scope::Window));
    h.take_commands();
    h.press_enter();
    assert_eq!(h.composer_text().trim_end(), "so 😂");
    assert!(!h.take_commands().iter().any(|c| matches!(c, Command::Send { .. })), "taking an emoji does not send");
    assert!(h.app().composer.emoji.is_empty());
    h.type_text(" :laugh");
    h.press(Key::Named(Named::ArrowRight), Modifiers::NONE);
    let second = h.app().composer.emoji[1];
    h.press(Key::Named(Named::Tab), Modifiers::NONE);
    assert_eq!(h.composer_text().trim_end(), format!("so 😂 {second}"));
    h.type_text(" :+1:");
    assert_eq!(h.composer_text().trim_end(), format!("so 😂 {second} 👍"));
    h.type_text(" at 10:30");
    assert!(h.app().composer.emoji.is_empty());
    h.press_enter();
    assert!(h.take_commands().iter().any(|c| matches!(c, Command::Send { .. })));
}

#[test]
fn escape_closes_the_emoji_row_and_keeps_the_words() {
    use iced::keyboard::{Key, Modifiers, key::Named};
    let mut h = Harness::new();
    h.click_text("Aarav Short", Scope::List);
    h.type_text(":smi");
    h.press(Key::Named(Named::Escape), Modifiers::NONE);
    h.system(Message::Key(Shortcut::Escape));
    assert!(h.app().composer.emoji.is_empty() && h.thread_chat().is_some());
    h.type_text("x");
    assert_eq!(h.composer_text().trim_end(), ":smix", "still writing");
}

#[test]
fn selected_words_can_be_formatted() {
    use iced::keyboard::{Key, Modifiers};
    let mut h = Harness::new();
    h.click_text("Aarav Short", Scope::List);
    h.type_text("hello");
    let ctrl = |h: &mut Harness, k: &str| h.press(Key::Character(k.into()), Modifiers::CTRL);
    ctrl(&mut h, "a");
    assert!(h.app().selecting());
    ctrl(&mut h, "b");
    assert_eq!(h.composer_text().trim_end(), "*hello*");
    ctrl(&mut h, "i");
    assert_eq!(h.composer_text().trim_end(), "_*hello*_");
    h.system(Message::Format(super::compose::Style::Quote));
    assert_eq!(h.composer_text().trim_end(), "> _*hello*_");
    h.system(Message::Format(super::compose::Style::Quote));
    ctrl(&mut h, "i");
    ctrl(&mut h, "b");
    assert_eq!(h.composer_text().trim_end(), "hello");
}

#[test]
fn message_info_opens_beside_the_chat_and_escape_closes_it() {
    let mut h = Harness::new();
    h.click_text("Aarav Short", Scope::List);
    let id = h.app().thread.as_ref().unwrap().messages.iter().rev().find(|m| m.from_me && m.status >= 2).unwrap().id.clone();
    let chat = h.thread_chat().unwrap().to_owned();
    h.system(Message::Menu(Some(Menu::Message(id.clone()))));
    h.click_text("Message info", Scope::Window);
    assert!(h.app().menu.is_none());
    assert!(h.has_text("Message info", Scope::Window) && h.has_text("Read", Scope::Window) && h.has_text("Delivered", Scope::Window), "{}", h.diagnostics());
    let event: crate::protocol::Event = serde_json::from_str(&format!(r#"{{"event":"receipts","updates":[{{"chat":"{chat}","id":"{id}","person":"{chat}","delivered":{0},"read":{0}}}]}}"#, engine::now())).unwrap();
    h.app_event(&event);
    h.system(Message::Engine(Update::Changed { chats: false, in_chats: vec![chat], merged: vec![] }));
    assert!(h.all_texts().iter().any(|s| s.starts_with("Today at")), "it is refreshed while open: {:?}", h.all_texts());
    h.system(Message::Key(Shortcut::Escape));
    assert!(h.app().info.is_none() && h.thread_chat().is_some());
}

#[test]
fn searching_a_chat_scrolls_to_an_old_message() {
    let mut h = Harness::new();
    h.click_text("Meera Long", Scope::List);
    assert!(!h.has_text("long message 040", Scope::Thread));
    h.click(Point::new(1180.0 - 32.0, super::frame::BAR_H + 25.0));
    h.click_text("Search", Scope::Window);
    h.type_text("message 040");
    assert_eq!(h.app().find.0, "message 040");
    h.click_text("long message 040", Scope::Window);
    assert!(h.app().menu.is_none());
    assert!(h.has_text("long message 040", Scope::Thread), "{}", h.diagnostics());
}

#[test]
fn dragging_the_edge_resizes_the_list_and_is_remembered() {
    let mut h = Harness::new();
    h.click_text("Aarav Short", Scope::List);
    let edge = view::RAIL_W + view::LIST_W;
    let drag = |h: &mut Harness, from: f32, to: f32| {
        h.move_to(Point::new(from, 300.0));
        h.button(mouse::Button::Left, true, Point::new(from, 300.0));
        h.move_to(Point::new(to, 300.0));
        h.button(mouse::Button::Left, false, Point::new(to, 300.0));
    };
    drag(&mut h, edge + 1.0, edge + 81.0);
    assert_eq!(h.app().list_width(), view::LIST_W + 80.0);
    assert_eq!(h.app().store.meta("list_w").unwrap().as_deref(), Some("460"));
    h.move_to(Point::new(300.0, 300.0));
    assert_eq!(h.app().list_width(), view::LIST_W + 80.0, "letting go ends it");
    drag(&mut h, edge + 80.0, 10.0);
    assert_eq!(h.app().list_width(), 280.0, "neither side can vanish");
    assert_eq!(h.thread_chat(), Some(SHORT_ID));
}

#[test]
fn profile_and_privacy_changes_are_sent_and_shown_at_once() {
    let mut h = Harness::new();
    let account = crate::engine::Account { name: "Asha".into(), about: "Busy".into(), privacy: [("last", "all"), ("online", "all"), ("readreceipts", "all"), ("groupadd", "all")].map(|(k, v)| (k.to_owned(), v.to_owned())).into(), ..Default::default() };
    h.system(Message::Go(Screen::You(Page::Profile)));
    assert!(h.take_commands().iter().any(|c| matches!(c, Command::Account)));
    h.system(Message::Engine(Update::Account(account)));
    h.click_text("Asha", Scope::Window);
    h.system(Message::Panel(Do::Type(panels::Field::Name, "Asha K".into())));
    h.system(Message::Panel(Do::Save));
    assert!(h.has_text("Asha K", Scope::Window));
    assert!(matches!(&h.take_commands()[..], [Command::Profile { name: Some(n), about: None, username: None }] if n == "Asha K"));

    h.system(Message::Go(Screen::You(Page::Privacy)));
    h.click_text("Last seen and online", Scope::Window);
    h.click_text("Nobody", Scope::Window);
    assert!(matches!(&h.take_commands()[..], [Command::Privacy { name: "last", value }] if value == "none"));
    h.press_escape();
    assert!(h.has_text("Nobody", Scope::Window), "the choice shows on the page before");
    h.click_text("Default message timer", Scope::Window);
    h.click_text("7 days", Scope::Window);
    assert!(matches!(h.take_commands()[..], [Command::Timer { seconds: 604_800 }]));
}

#[test]
fn chats_can_be_selected_and_changed_together() {
    let mut h = Harness::new();
    h.system(Message::Panel(Do::Select(true)));
    h.click_text("Aarav Short", Scope::List);
    h.click_text("Meera Long", Scope::List);
    assert!(h.thread_chat().is_none(), "ticking does not open the chat");
    assert!(h.has_text("2 selected", Scope::Window));
    h.system(Message::Panel(Do::Bulk(panels::Bulk::Archive)));
    let sent = h.take_commands();
    assert_eq!(sent.iter().filter(|c| matches!(c, Command::Flag { flag: Flag::Archived(true), .. })).count(), 2, "{sent:?}");
    assert!(h.app().side.picked.is_none());
}

#[test]
fn search_shows_messages_and_opens_them_where_they_are() {
    let mut h = Harness::new();
    h.system(Message::Search("message 040".into()));
    let path = h.app().store.path().unwrap();
    let hits = crate::store::search(&path, "message 040").unwrap();
    assert!(!hits.messages.is_empty());
    let first = hits.messages[0].clone();
    h.system(Message::Panel(Do::Searched("other".into(), hits.clone())));
    assert!(h.app().side.hits.messages.is_empty(), "an answer to older words is dropped");
    h.system(Message::Panel(Do::Searched("message 040".into(), hits)));
    assert!(h.has_text("Messages", Scope::List));
    h.system(Message::Panel(Do::Show(first.chat.clone(), first.id.clone())));
    assert_eq!(h.thread_chat(), Some(first.chat.as_str()));
    assert!(h.app().thread.as_ref().unwrap().messages.iter().any(|m| m.id == first.id));
    h.system(Message::Search("zzzz nothing".into()));
    h.system(Message::Panel(Do::Searched("zzzz nothing".into(), Default::default())));
    assert!(h.has_text("No chats, contacts or messages found", Scope::List));
}

#[test]
fn a_new_group_needs_a_name_and_people() {
    let mut h = Harness::new();
    h.app_store_contact("919833333333@s.whatsapp.net", "Zoya Contact");
    h.system(Message::Go(Screen::NewGroup));
    h.click_text("Zoya Contact", Scope::Window);
    h.system(Message::Panel(Do::Create));
    assert!(h.take_commands().is_empty(), "no name yet");
    h.system(Message::Panel(Do::Type(panels::Field::Group, "Trip".into())));
    h.click_text("Create group", Scope::Window);
    assert!(matches!(&h.take_commands()[..], [Command::Group { name, people }] if name == "Trip" && people.len() == 1));
}

#[test]
fn the_lock_hides_everything_until_the_password() {
    let mut h = Harness::new();
    h.click_text("Aarav Short", Scope::List);
    h.system(Message::Panel(Do::Lock));
    assert_eq!(h.app().screen, Screen::You(Page::Lock), "asks for a password first");
    let type_in = |h: &mut Harness, f, s: &str| h.system(Message::Panel(Do::Type(f, s.into())));
    type_in(&mut h, panels::Field::Password, "secret1");
    type_in(&mut h, panels::Field::Again, "secret2");
    h.system(Message::Panel(Do::SetLock));
    assert!(h.has_text("The passwords are not the same", Scope::Window));
    type_in(&mut h, panels::Field::Again, "secret1");
    h.system(Message::Panel(Do::SetLock));
    let kept = h.app().store.meta("lock").unwrap().unwrap();
    assert!(kept.starts_with("$argon2") && !kept.contains("secret1"));

    h.system(Message::Panel(Do::Lock));
    assert!(h.app().side.locked && h.thread_chat().is_none());
    assert!(h.has_text("whats-rs is locked", Scope::Window) && !h.has_text("Aarav Short", Scope::Window));
    h.take_commands();
    h.system(Message::Open(SHORT_ID.into()));
    h.press_search_shortcut();
    assert!(h.thread_chat().is_none() && h.take_commands().is_empty(), "nothing works behind the lock");
    type_in(&mut h, panels::Field::Password, "wrong");
    h.system(Message::Panel(Do::Unlock));
    assert!(h.app().side.locked && h.has_text("Wrong password", Scope::Window));
    type_in(&mut h, panels::Field::Password, "secret1");
    h.system(Message::Panel(Do::Unlock));
    assert!(!h.app().side.locked && h.has_text("Aarav Short", Scope::List));
}

#[test]
fn panels_slide_as_whatsapps_do_and_the_list_keeps_its_place() {
    use bubble::Turn;
    let mut h = Harness::new();
    let mut go = |to, want: Option<Turn>| {
        h.system(Message::Go(to));
        assert_eq!(h.app().turn.map(|t| t.1), want, "{to:?}");
        h.system(Message::Turned);
        assert!(h.app().turn.is_none());
    };
    go(Screen::You(Page::Home), None);
    go(Screen::You(Page::Profile), None);
    go(Screen::You(Page::Home), None);
    go(Screen::You(Page::Privacy), Some(Turn::Next));
    go(Screen::You(Page::Choose("last")), Some(Turn::Next));
    go(Screen::You(Page::Privacy), Some(Turn::Back));
    go(Screen::You(Page::Home), Some(Turn::Back));
    go(Screen::Chats, None);
    go(Screen::Starred, Some(Turn::Cover));
    go(Screen::Chats, Some(Turn::Uncover));
    assert!(h.has_text("Aarav Short", Scope::List));
}

#[test]
fn our_photo_can_be_seen_large_and_removed_only_after_asking() {
    let mut h = Harness::new();
    let me = h.app().side.me.clone().expect("our own number");
    h.system(Message::Engine(Update::Link { state: Link::Open, qr: None }));
    h.app_photo(&me, "missing.jpg");
    h.system(Message::Go(Screen::You(Page::Profile)));
    h.take_commands();
    h.system(Message::Menu(Some(Menu::OwnPhoto)));
    h.click_text("View photo", Scope::Window);
    assert_eq!(h.app().menu, Some(Menu::Photo(me.clone())));
    assert!(h.take_commands().iter().any(|c| matches!(c, Command::FullPhoto { chat } if *chat == me)));
    let dot = |v: u8| iced::widget::image::Handle::from_rgba(1, 1, vec![v; 4]);
    h.system(Message::Panel(Do::Viewed(me.clone(), true, Some(dot(1)))));
    let large = h.app().viewer.clone().unwrap().id();
    h.system(Message::Panel(Do::Viewed(me.clone(), false, Some(dot(2)))));
    assert_eq!(h.app().viewer.clone().unwrap().id(), large, "the small one never replaces it");
    h.press_escape();
    assert!(h.app().menu.is_none());

    h.system(Message::Menu(Some(Menu::OwnPhoto)));
    h.click_text("Remove photo", Scope::Window);
    assert!(h.has_text("Remove your profile photo?", Scope::Window));
    assert!(!h.take_commands().iter().any(|c| matches!(c, Command::OwnPhoto { .. })));
    h.click_text("Remove", Scope::Window);
    assert!(h.take_commands().iter().any(|c| matches!(c, Command::OwnPhoto { path: None })));
}

#[test]
fn a_notification_waits_for_its_photo_but_not_for_long() {
    let mut h = Harness::new();
    h.system(Message::Engine(Update::Link { state: Link::Open, qr: None }));
    let id = "short-001".to_owned();
    h.forget_photos();
    h.take_commands();
    h.only(Message::Engine(Update::Notify { chat: SHORT_ID.into(), id: id.clone() }));
    assert_eq!(h.app().notes.len(), 1);
    h.only(Message::Engine(Update::ProfilePhoto { chat: SHORT_ID.into(), path: None }));
    assert!(h.app().notes.is_empty(), "shown as soon as we know");
    h.system(Message::Engine(Update::Notify { chat: SHORT_ID.into(), id }));
    assert!(h.app().notes.is_empty(), "and at once from then on");
}

fn call_info(id: &str, chat: &str, direction: crate::protocol::CallDirection, phase: crate::protocol::CallPhase) -> crate::protocol::CallInfo {
    crate::protocol::CallInfo {
        id: id.into(), chat: Some(chat.into()), direction, group: false,
        video: false, video_on: false, muted: false, phase, name: Some("Meera".into()),
        since: None, upgrade: false, reason: None, detail: None,
    }
}

#[test]
fn incoming_voice_call_can_be_answered_muted_upgraded_and_ended() {
    use crate::protocol::{CallDirection, CallPhase};
    let mut h = Harness::new();
    h.take_commands();
    let ringing = call_info("call-1", SHORT_ID, CallDirection::Incoming, CallPhase::Ringing);
    h.system(Message::Engine(Update::Call(ringing.clone())));
    assert!(h.has_text("Incoming voice call", Scope::Window));
    assert!(h.has_text("Accept", Scope::Window) && h.has_text("Decline", Scope::Window));
    assert!(h.has_text(SHORT_NAME, Scope::Window), "the call screen names the caller");

    h.click_text("Accept", Scope::Window);
    let commands = h.take_commands();
    assert!(matches!(&commands[..], [Command::Answer { id, video: false }] if id == "call-1"), "{commands:?}");
    assert_eq!(h.app().call.as_ref().unwrap().info.phase, CallPhase::Ringing);
    assert!(h.app().call.as_ref().unwrap().accepting, "the call stays ringing visually until the bridge answers");
    assert!(h.has_text("Answering…", Scope::Window) && !h.has_text("Accept", Scope::Window));

    let mut connecting = ringing.clone();
    connecting.phase = CallPhase::Connecting;
    h.system(Message::Engine(Update::Call(connecting)));
    assert!(h.has_text("Connecting…", Scope::Window));
    let mut active = ringing.clone();
    active.phase = CallPhase::Active;
    active.since = Some(1_000);
    h.system(Message::Engine(Update::Call(active.clone())));
    assert!(h.has_text("Voice call", Scope::Window));
    for label in ["Mute", "Video", "End"] { assert!(h.has_text(label, Scope::Window), "missing {label}"); }

    h.click_text("Mute", Scope::Window);
    assert!(matches!(&h.take_commands()[..], [Command::MuteCall { id, muted: true }] if id == "call-1"));
    assert!(h.has_text("Unmute", Scope::Window), "the button flips at once");

    h.click_text("Video", Scope::Window);
    assert!(matches!(&h.take_commands()[..], [Command::VideoCall { id, on: true }] if id == "call-1"));

    let mut upgraded = active.clone();
    upgraded.video = true;
    upgraded.video_on = true;
    h.system(Message::Engine(Update::Call(upgraded)));
    assert!(h.has_text("Video call", Scope::Window));
    assert!(h.has_text("Camera off", Scope::Window));
    h.click_text("Camera off", Scope::Window);
    assert!(matches!(&h.take_commands()[..], [Command::VideoCall { id, on: false }] if id == "call-1"));

    h.click_text("End", Scope::Window);
    assert!(matches!(&h.take_commands()[..], [Command::Hangup { id }] if id == "call-1"));
    assert!(h.has_text("Call ended", Scope::Window));
    h.click_text("Close", Scope::Window);
    assert!(h.app().call.is_none(), "Close dismisses the ended call");
}

#[test]
fn incoming_video_call_offers_video_or_voice_answer_and_decline() {
    use crate::protocol::{CallDirection, CallPhase};
    let mut h = Harness::new();
    h.take_commands();
    let mut ringing = call_info("call-v", LONG_ID, CallDirection::Incoming, CallPhase::Ringing);
    ringing.video = true;
    h.system(Message::Engine(Update::Call(ringing.clone())));
    assert!(h.has_text("Incoming video call", Scope::Window));
    for label in ["Accept", "Voice only", "Decline"] { assert!(h.has_text(label, Scope::Window), "missing {label}"); }

    h.click_text("Voice only", Scope::Window);
    assert!(matches!(&h.take_commands()[..], [Command::Answer { id, video: false }] if id == "call-v"));
    h.system(Message::Engine(Update::Call(ringing)));
    h.click_text("Accept", Scope::Window);
    assert!(matches!(&h.take_commands()[..], [Command::Answer { id, video: true }] if id == "call-v"));

    h.system(Message::Engine(Update::Call(call_info("call-v", LONG_ID, CallDirection::Incoming, CallPhase::Ringing))));
    h.click_text("Decline", Scope::Window);
    assert!(matches!(&h.take_commands()[..], [Command::Decline { id }] if id == "call-v"));
    assert!(h.has_text("Call declined", Scope::Window));
}

#[test]
fn a_video_upgrade_request_is_shown_and_accepted() {
    use crate::protocol::{CallDirection, CallPhase};
    let mut h = Harness::new();
    h.take_commands();
    let mut active = call_info("call-u", SHORT_ID, CallDirection::Incoming, CallPhase::Active);
    active.since = Some(1_000);
    active.upgrade = true;
    h.system(Message::Engine(Update::Call(active)));
    assert!(h.has_text("Aarav Short wants to turn on video", Scope::Window));
    assert!(h.has_text("Turn on", Scope::Window));
    h.click_text("Turn on", Scope::Window);
    assert!(matches!(&h.take_commands()[..], [Command::VideoCall { id, on: true }] if id == "call-u"));
}

#[test]
fn the_call_screen_hides_who_is_calling_when_locked_and_can_still_decline() {
    use crate::protocol::{CallDirection, CallPhase};
    let mut h = Harness::new();
    h.app.side.locked = true;
    h.take_commands();
    let ringing = call_info("call-l", SHORT_ID, CallDirection::Incoming, CallPhase::Ringing);
    h.system(Message::Engine(Update::Call(ringing)));
    assert!(h.has_text("Incoming call", Scope::Window));
    assert!(!h.has_text("Incoming voice call", Scope::Window));
    assert!(!h.has_text(SHORT_NAME, Scope::Window), "the caller's name stays behind the lock");
    h.click_text("Decline", Scope::Window);
    assert!(matches!(&h.take_commands()[..], [Command::Decline { id }] if id == "call-l"));
}

#[test]
fn starting_a_call_needs_a_connection_and_a_free_line() {
    use crate::protocol::{CallDirection, CallPhase};
    let mut h = Harness::new();
    h.take_commands();
    h.system(Message::StartCall { chat: SHORT_ID.into(), video: false });
    assert!(h.take_commands().is_empty());
    assert!(h.app().problem.as_deref().is_some_and(|p| p.contains("Connect to WhatsApp")));

    h.system(Message::Engine(Update::Link { state: Link::Open, qr: None }));
    h.take_commands();
    h.system(Message::StartCall { chat: SHORT_ID.into(), video: true });
    assert!(matches!(&h.take_commands()[..], [Command::Call { chat, video: true }] if chat == SHORT_ID));

    h.system(Message::Engine(Update::Call(call_info("call-o", SHORT_ID, CallDirection::Outgoing, CallPhase::Offering))));
    h.take_commands();
    h.system(Message::StartCall { chat: LONG_ID.into(), video: false });
    assert!(h.take_commands().is_empty());
    assert_eq!(h.app().problem.as_deref(), Some("You are already in a call."));
}

#[test]
fn a_missed_call_while_offline_leaves_a_notice_and_a_lost_bridge_ends_the_screen() {
    use crate::protocol::{CallDirection, CallPhase};
    let mut h = Harness::new();
    h.take_commands();
    let mut missed = call_info("call-m", SHORT_ID, CallDirection::Incoming, CallPhase::Ended);
    missed.reason = Some("missed".into());
    missed.detail = Some("Missed while offline".into());
    h.system(Message::Engine(Update::Call(missed)));
    assert!(h.app().call.is_none());
    assert!(h.app().problem.as_deref().is_some_and(|p| p.contains("Missed call from Aarav Short")));

    let mut active = call_info("call-a", SHORT_ID, CallDirection::Outgoing, CallPhase::Active);
    active.since = Some(1_000);
    h.system(Message::Engine(Update::Call(active)));
    assert!(h.app().call.is_some());
    h.system(Message::Engine(Update::CallLost));
    assert_eq!(h.app().call.as_ref().unwrap().info.phase, CallPhase::Ended);
    assert!(h.has_text("Connection lost", Scope::Window));
}

#[test]
fn a_call_can_be_minimized_to_a_bar_and_expanded_or_redialled() {
    use crate::protocol::{CallDirection, CallPhase};
    let mut h = Harness::new();
    h.system(Message::Engine(Update::Link { state: Link::Open, qr: None }));
    h.take_commands();
    let mut active = call_info("call-m", SHORT_ID, CallDirection::Outgoing, CallPhase::Active);
    active.since = Some(1_000);
    h.system(Message::Engine(Update::Call(active)));
    assert!(h.has_text("Mute", Scope::Window));
    h.only(Message::Call(call::CallAction::Minimize));
    assert!(h.app().call_minimized);
    assert!(!h.has_text("End", Scope::Window), "the full call screen is gone");
    assert!(h.has_text("Voice call", Scope::Window) || h.has_text("Voice call · ", Scope::Window) || h.has_text("Aarav Short", Scope::Window));
    // The compact bar controls still work.
    h.only(Message::Call(call::CallAction::ToggleMute));
    assert!(matches!(&h.take_commands()[..], [Command::MuteCall { id, muted: true }] if id == "call-m"));
    h.only(Message::Call(call::CallAction::Expand));
    assert!(!h.app().call_minimized);
    assert!(h.has_text("Mute", Scope::Window) || h.has_text("Unmute", Scope::Window));

    h.only(Message::Call(call::CallAction::Hangup));
    assert!(matches!(&h.take_commands()[..], [Command::Hangup { id }] if id == "call-m"));
    assert!(h.has_text("Call ended", Scope::Window));
    assert!(h.has_text("Call again", Scope::Window), "a direct call can be redialled from the ended screen");
    h.click_text("Call again", Scope::Window);
    assert!(matches!(&h.take_commands()[..], [Command::Call { chat, video: false }] if chat == SHORT_ID));
}

#[test]
fn a_waiting_call_link_says_it_is_waiting_and_a_video_link_can_be_joined_with_or_without_video() {
    use crate::protocol::{CallInfo, CallDirection, CallPhase};
    let mut h = Harness::new();
    h.system(Message::Engine(Update::Link { state: Link::Open, qr: None }));
    h.take_commands();
    h.system(Message::Menu(Some(Menu::JoinCall)));
    assert!(h.has_text("Join a call link", Scope::Window));
    assert!(h.has_text("Join call", Scope::Window) && h.take_commands().is_empty(), "nothing to join until a valid link is typed");
    h.only(Message::JoinInput("https://call.whatsapp.com/video/ABC123".into()));
    assert!(h.has_text("Join with video", Scope::Window) && h.has_text("Join without video", Scope::Window), "{}", h.diagnostics());
    h.click_text("Join without video", Scope::Window);
    assert!(matches!(&h.take_commands()[..], [Command::JoinCall { link, video: false }] if link == "https://call.whatsapp.com/video/ABC123"));
    assert!(h.app().menu.is_none());

    let link = CallInfo {
        id: "L1".into(), chat: None, direction: CallDirection::Outgoing, group: true, video: true, video_on: false, muted: false,
        phase: CallPhase::Waiting, name: Some("Call link".into()), since: None, upgrade: false, reason: None, detail: None,
    };
    h.system(Message::Engine(Update::Call(link)));
    assert!(h.has_text("Call link", Scope::Window));
    assert!(h.has_text("Waiting to be let in…", Scope::Window));
    assert!(h.has_text("Cancel", Scope::Window) && !h.has_text("Mute", Scope::Window));
}

#[test]
fn call_links_in_messages_offer_a_join_button_and_prefill_the_dialog() {
    use crate::protocol::Event as BridgeEvent;
    let mut h = Harness::new();
    h.system(Message::Engine(Update::Link { state: Link::Open, qr: None }));
    let event: BridgeEvent = serde_json::from_str(r#"{"event":"messages","origin":"live","messages":[{"id":"link-1","chat":"919800000001@s.whatsapp.net","sender":"919800000001@s.whatsapp.net","senderName":"Aarav Short","fromMe":false,"ts":4102444800,"kind":"text","text":"Join the call: https://call.whatsapp.com/voice/TOKEN123","status":3}]}"#).unwrap();
    h.app.store.apply(910_000, &event, 4_102_444_800).unwrap();
    h.system(Message::Engine(Update::Changed { chats: true, in_chats: vec![SHORT_ID.into()], merged: vec![] }));
    h.click_text("Aarav Short", Scope::List);
    assert!(h.has_text("Join voice call", Scope::Thread), "a call link in a message gets a Join button");
    h.click_text("Join voice call", Scope::Thread);
    assert_eq!(h.app().menu, Some(Menu::JoinCall));
    assert!(h.has_text("Join call", Scope::Window), "a voice link offers a voice call");
    h.take_commands();
    h.click_text("Join call", Scope::Window);
    assert!(matches!(&h.take_commands()[..], [Command::JoinCall { link, video: false }] if link == "https://call.whatsapp.com/voice/TOKEN123"));
}

#[test]
fn call_link_parsing_accepts_whatsapp_links_and_rejects_lookalikes() {
    assert_eq!(call::call_link_in("Hey https://call.whatsapp.com/video/ABC. join!"), Some("https://call.whatsapp.com/video/ABC".into()));
    assert_eq!(call::call_link_in("(https://web.whatsapp.com/call/voice/XYZ)"), Some("https://web.whatsapp.com/call/voice/XYZ".into()));
    assert!(call::link_is_video("https://call.whatsapp.com/video/ABC"));
    assert!(!call::link_is_video("https://call.whatsapp.com/voice/ABC"));
    assert_eq!(call::call_link_in("https://example.com/video/ABC"), None);
    assert_eq!(call::call_link_in("https://call.whatsapp.com/video/"), None);
    assert_eq!(call::call_link_in("no links here"), None);
}

#[test]
fn local_self_view_frames_show_while_the_camera_is_on() {
    use crate::protocol::{CallDirection, CallPhase};
    let mut h = Harness::new();
    let mut active = call_info("call-s", SHORT_ID, CallDirection::Outgoing, CallPhase::Active);
    active.video = true;
    active.video_on = true;
    active.since = Some(1_000);
    h.system(Message::Engine(Update::Call(active)));
    h.system(Message::Engine(Update::CallFrame { id: "call-s".into(), jpeg: vec![1, 2, 3], local: true }));
    assert!(h.app().call.as_ref().unwrap().local_frame.is_some());
    let mut off = h.app().call.as_ref().unwrap().info.clone();
    off.video_on = false;
    h.system(Message::Engine(Update::Call(off)));
    assert!(h.app().call.as_ref().unwrap().local_frame.is_none(), "turning the camera off clears the self-view");
}

#[test]
fn a_group_notification_uses_the_senders_photo() {
    use crate::protocol::Event as BridgeEvent;
    let mut h = Harness::new();
    h.system(Message::Engine(Update::Link { state: Link::Open, qr: None }));
    h.take_commands();
    for raw in [
        r#"{"event":"chats","chats":[{"id":"120363000000000099@g.us","name":"Trip","ts":4102444800}]}"#,
        r#"{"event":"messages","origin":"live","messages":[{"id":"g1","chat":"120363000000000099@g.us","sender":"919800000002@s.whatsapp.net","senderName":"Meera Long","fromMe":false,"ts":4102444800,"kind":"text","text":"hello group","status":3}]}"#,
    ] {
        let event: BridgeEvent = serde_json::from_str(raw).unwrap();
        h.app.store.apply(920_000 + raw.len() as i64, &event, 4_102_444_800).unwrap();
    }
    h.forget_photos();
    h.take_commands();
    h.only(Message::Engine(Update::Notify { chat: "120363000000000099@g.us".into(), id: "g1".into() }));
    assert_eq!(h.app().notes.len(), 1);
    assert_eq!(h.app().notes[0].3, LONG_ID, "the picture comes from the group member who wrote, not the group icon");
    let sent = h.take_commands();
    assert!(sent.iter().any(|c| matches!(c, Command::ProfilePhoto { chat } if chat == LONG_ID)), "{sent:?}");
    h.only(Message::Engine(Update::ProfilePhoto { chat: LONG_ID.into(), path: Some("C:/photos/meera.jpg".into()) }));
    assert!(h.app().notes.is_empty(), "the notification is shown as soon as the sender's photo arrives");
}

#[test]
fn group_photo_and_timeout_cannot_flush_another_senders_notification() {
    let mut h = Harness::new();
    let group = "123@g.us";
    for id in [SHORT_ID, LONG_ID] {
        h.app.avatars.inflight.insert(id.into());
        h.app.notes.push((group.into(), "Trip".into(), "hello".into(), id.into(), id.into()));
    }
    h.app.avatars.known.insert(group.into(), "group.jpg".into());
    h.app.announce(group, None);
    assert_eq!(h.app.notes.len(), 2);
    h.app.announce("", Some(SHORT_ID));
    assert_eq!(h.app.notes.len(), 1);
    assert_eq!(h.app.notes[0].3, LONG_ID);
    h.app.avatars.inflight.remove(LONG_ID);
    h.app.announce(LONG_ID, None);
    assert!(h.app.notes.is_empty());
}

#[test]
fn media_viewer_opens_downloads_and_navigates_without_leaving_the_app() {
    let mut h = Harness::new();
    let event = serde_json::from_value(serde_json::json!({"event":"messages","origin":"history","messages":[
        {"id":"photo-viewer","chat":SHORT_ID,"fromMe":false,"ts":4102444798_i64,"kind":"image","text":"Photo caption","status":3},
        {"id":"gif-viewer","chat":SHORT_ID,"fromMe":false,"ts":4102444799_i64,"kind":"gif","text":"GIF caption","status":3}
    ]})).unwrap();
    h.app.store.apply(930_012, &event, 4_102_444_800).unwrap();
    h.system(Message::Open(SHORT_ID.into()));
    h.take_commands();
    h.system(Message::File("photo-viewer".into()));
    assert_eq!(h.app.media.as_ref().unwrap().id, "photo-viewer");
    assert!(h.take_commands().iter().any(|c| matches!(c, Command::Download { id, .. } if id == "photo-viewer")));
    h.system(Message::MediaStep(1));
    assert_eq!(h.app.media.as_ref().unwrap().id, "gif-viewer");
    h.system(Message::Key(Shortcut::Escape));
    assert!(h.app.media.is_none());
}

#[test]
fn own_presence_follows_focus_and_reconnects() {
    let mut h = Harness::new();
    h.take_commands();
    h.system(Message::Engine(Update::Link { state: Link::Open, qr: None }));
    let sent = h.take_commands();
    assert!(sent.iter().any(|c| matches!(c, Command::Presence { online: true })), "focused at connect means online: {sent:?}");
    assert!(
        sent.iter().any(|c| matches!(c, Command::Watch { chats } if chats.contains(&SHORT_ID.to_owned()) && chats.contains(&LONG_ID.to_owned()))),
        "connecting watches recent chats: {sent:?}"
    );

    h.system(Message::Focus(false));
    let sent = h.take_commands();
    assert!(sent.iter().any(|c| matches!(c, Command::Presence { online: false })), "blurring means unavailable: {sent:?}");
    h.system(Message::Focus(false));
    assert!(!h.take_commands().iter().any(|c| matches!(c, Command::Presence { .. })), "unchanged focus does not repeat presence");
    h.system(Message::Focus(true));
    let sent = h.take_commands();
    assert!(sent.iter().any(|c| matches!(c, Command::Presence { online: true })), "focusing means available: {sent:?}");

    h.click_text("Aarav Short", Scope::List);
    let sent = h.take_commands();
    assert!(
        sent.iter().any(|c| matches!(c, Command::Watch { chats } if chats == &vec![SHORT_ID.to_owned()])),
        "opening a chat watches it too: {sent:?}"
    );

    // Unfocused while the connection drops, then connected again: still unavailable.
    h.system(Message::Focus(false));
    h.take_commands();
    h.system(Message::Engine(Update::Link { state: Link::Offline, qr: None }));
    h.take_commands();
    h.system(Message::Engine(Update::Link { state: Link::Open, qr: None }));
    let sent = h.take_commands();
    assert!(sent.iter().any(|c| matches!(c, Command::Presence { online: false })), "reconnect keeps the unfocused state: {sent:?}");
    assert!(
        sent.iter().any(|c| matches!(c, Command::Watch { chats } if chats.contains(&SHORT_ID.to_owned()))),
        "reconnect watches chats again: {sent:?}"
    );
}

#[test]
fn presence_shows_online_and_typing_in_header_and_chat_list() {
    let mut h = Harness::new();
    h.system(Message::Engine(Update::Link { state: Link::Open, qr: None }));
    h.click_text("Aarav Short", Scope::List);
    h.take_commands();

    h.system(Message::Engine(Update::Presence { chat: SHORT_ID.into(), online: true, typing: false, last_seen: None }));
    assert!(h.has_text("online", Scope::Window), "an online contact shows in the header");
    h.system(Message::Engine(Update::Presence { chat: SHORT_ID.into(), online: true, typing: true, last_seen: None }));
    assert!(h.has_text("typing…", Scope::Window), "typing shows in the header");
    assert!(h.has_text("typing…", Scope::List), "the open chat's list row also shows typing");
    assert!(!h.has_text("online", Scope::Window), "typing replaces online in the header");

    h.system(Message::Engine(Update::Presence { chat: SHORT_ID.into(), online: true, typing: false, last_seen: None }));
    assert!(h.has_text("online", Scope::Window));
    assert!(!h.has_text("typing…", Scope::List), "typing clears when it pauses");

    // A chat that is not open still shows typing in the chat list.
    h.system(Message::Engine(Update::Presence { chat: LONG_ID.into(), online: true, typing: true, last_seen: None }));
    assert!(h.has_text("typing…", Scope::List));
    assert!(h.has_text("online", Scope::Window), "the open chat keeps its own online status");

    h.system(Message::Engine(Update::Presence { chat: SHORT_ID.into(), online: false, typing: false, last_seen: None }));
    h.system(Message::Engine(Update::Presence { chat: LONG_ID.into(), online: false, typing: false, last_seen: None }));
    assert!(!h.has_text("online", Scope::Window));
    assert!(!h.has_text("typing…", Scope::Window));
    assert!(!h.has_text("typing…", Scope::List));
    assert!(!h.visible_texts(Scope::Window).iter().any(|t| t.starts_with("last seen")), "no last seen when WhatsApp did not share one");

    // Last seen shows while the contact is away, survives another unavailable
    // update without a fresh timestamp, and is hidden and forgotten when online.
    let now = engine::now();
    h.system(Message::Engine(Update::Presence { chat: SHORT_ID.into(), online: false, typing: false, last_seen: Some(now) }));
    assert!(h.visible_texts(Scope::Window).iter().any(|t| t.starts_with("last seen today at ")), "last seen shows in the header: {:?}", h.visible_texts(Scope::Window));
    h.system(Message::Engine(Update::Presence { chat: SHORT_ID.into(), online: false, typing: false, last_seen: None }));
    assert!(h.visible_texts(Scope::Window).iter().any(|t| t.starts_with("last seen today at ")), "known last seen survives an unavailable update without a timestamp");
    h.system(Message::Engine(Update::Presence { chat: SHORT_ID.into(), online: true, typing: false, last_seen: None }));
    assert!(h.has_text("online", Scope::Window));
    assert!(!h.visible_texts(Scope::Window).iter().any(|t| t.starts_with("last seen")), "online hides last seen");
    h.system(Message::Engine(Update::Presence { chat: SHORT_ID.into(), online: false, typing: false, last_seen: None }));
    assert!(!h.visible_texts(Scope::Window).iter().any(|t| t.starts_with("last seen")), "old last seen is not reused after they were online");
    h.system(Message::Engine(Update::Presence { chat: SHORT_ID.into(), online: true, typing: true, last_seen: None }));
    assert!(h.has_text("typing…", Scope::Window));
    assert!(!h.visible_texts(Scope::Window).iter().any(|t| t.starts_with("last seen")), "typing hides last seen");

    // A message ends typing immediately (keeping online) when the paused update is lost.
    h.system(Message::Engine(Update::Presence { chat: SHORT_ID.into(), online: true, typing: true, last_seen: None }));
    assert!(h.has_text("typing…", Scope::Window));
    h.system(Message::Engine(Update::TypingEnded { chat: SHORT_ID.into() }));
    assert!(h.has_text("online", Scope::Window), "a message makes them online, not typing");
    assert!(!h.has_text("typing…", Scope::Window));
    assert!(!h.has_text("typing…", Scope::List));

    // Typing also expires after 12 seconds if no pause ever arrives.
    h.system(Message::Engine(Update::Presence { chat: SHORT_ID.into(), online: true, typing: true, last_seen: None }));
    assert!(h.has_text("typing…", Scope::Window));
    h.app.presence.get_mut(SHORT_ID).unwrap().typing_at = Some(std::time::Instant::now() - std::time::Duration::from_secs(13));
    h.only(Message::PresenceTick);
    assert!(h.has_text("online", Scope::Window), "after the timeout they still show as online");
    assert!(!h.has_text("typing…", Scope::Window));
    assert!(!h.has_text("typing…", Scope::List));

    // A dropped connection clears stale live presence, including last seen.
    h.system(Message::Engine(Update::Presence { chat: SHORT_ID.into(), online: false, typing: false, last_seen: Some(now) }));
    assert!(h.visible_texts(Scope::Window).iter().any(|t| t.starts_with("last seen today at ")));
    h.system(Message::Engine(Update::Link { state: Link::Offline, qr: None }));
    assert!(!h.has_text("typing…", Scope::Window));
    assert!(!h.has_text("online", Scope::Window));
    assert!(!h.visible_texts(Scope::Window).iter().any(|t| t.starts_with("last seen")), "disconnect clears last seen");
}

#[test]
fn call_chip_sits_between_filters_and_first_chat_and_voice_calls_stay_compact() {
    use crate::protocol::{CallDirection, CallPhase};
    let mut h = Harness::new();
    h.take_commands();
    let ringing = call_info("call-chip", SHORT_ID, CallDirection::Incoming, CallPhase::Ringing);
    h.system(Message::Engine(Update::Call(ringing.clone())));
    assert!(!h.app().call.as_ref().unwrap().expanded, "an incoming call starts in the chip");
    assert!(h.has_text("Incoming voice call", Scope::Window));
    assert!(h.has_text("Decline", Scope::Window) && h.has_text("Accept", Scope::Window));

    let chip = h.hit("Incoming voice call", Scope::Window).bounds;
    let filters = h.hit("All", Scope::Window).bounds;
    let first_chat = h.hit(SHORT_NAME, Scope::List).bounds;
    assert!(filters.y + filters.height <= chip.y, "chip sits below the filter chips: filters {filters:?}, chip {chip:?}");
    assert!(chip.y + chip.height <= first_chat.y, "chip sits above the first chat: chip {chip:?}, first chat {first_chat:?}");

    h.click_text("Accept", Scope::Window);
    assert!(matches!(&h.take_commands()[..], [Command::Answer { id, video: false }] if id == "call-chip"));
    let mut active = ringing;
    active.phase = CallPhase::Active;
    active.since = Some(1_000);
    h.system(Message::Engine(Update::Call(active)));
    assert!(!h.app().call.as_ref().unwrap().expanded, "an answered voice call stays in the chip");
    assert!(h.has_text("Voice call", Scope::Window) && h.has_text("Mute", Scope::Window) && h.has_text("End", Scope::Window));
    assert!(h.has_text(SHORT_NAME, Scope::List), "the chat list stays visible under the call chip");
}

#[test]
fn video_calls_enlarge_only_when_answered_with_video() {
    use crate::protocol::{CallDirection, CallPhase};
    let mut h = Harness::new();
    h.take_commands();

    // An incoming video call rings as a chip; answering voice-only keeps it compact.
    let mut ringing = call_info("call-v2", LONG_ID, CallDirection::Incoming, CallPhase::Ringing);
    ringing.video = true;
    h.system(Message::Engine(Update::Call(ringing.clone())));
    assert!(!h.app().call.as_ref().unwrap().expanded);
    assert!(h.has_text("Incoming video call", Scope::Window) && h.has_text("Voice only", Scope::Window) && h.has_text("Accept", Scope::Window));
    h.click_text("Voice only", Scope::Window);
    assert!(matches!(&h.take_commands()[..], [Command::Answer { id, video: false }] if id == "call-v2"));
    let mut voice = ringing.clone();
    voice.phase = CallPhase::Active;
    voice.since = Some(1_000);
    h.system(Message::Engine(Update::Call(voice)));
    assert!(!h.app().call.as_ref().unwrap().expanded, "voice-only answer stays in the chip");
    h.only(Message::Call(call::CallAction::Hangup));
    h.take_commands();
    h.only(Message::Call(call::CallAction::Close));

    // Answering the same video call with video enlarges it when it connects.
    let mut ringing = call_info("call-v3", LONG_ID, CallDirection::Incoming, CallPhase::Ringing);
    ringing.video = true;
    h.system(Message::Engine(Update::Call(ringing.clone())));
    h.click_text("Accept", Scope::Window);
    assert!(matches!(&h.take_commands()[..], [Command::Answer { id, video: true }] if id == "call-v3"));
    let mut connecting = ringing.clone();
    connecting.phase = CallPhase::Connecting;
    connecting.video_on = true;
    h.system(Message::Engine(Update::Call(connecting)));
    assert!(h.app().call.as_ref().unwrap().expanded, "an answered video call enlarges to full screen");
    assert!(h.has_text("Camera off", Scope::Window), "the full video controls are shown");

    // Folding the full-screen video call returns it to the list chip; expanding brings it back.
    h.only(Message::Call(call::CallAction::Minimize));
    assert!(!h.app().call.as_ref().unwrap().expanded && !h.app().call_minimized);
    assert!(h.has_text("Camera off", Scope::Window));
    h.only(Message::Call(call::CallAction::Expand));
    assert!(h.app().call.as_ref().unwrap().expanded);
    h.only(Message::Call(call::CallAction::Hangup));
    h.take_commands();
    h.only(Message::Call(call::CallAction::Close));

    // An outgoing video call stays a chip while ringing, then enlarges once answered.
    let mut offering = call_info("call-out", SHORT_ID, CallDirection::Outgoing, CallPhase::Offering);
    offering.video = true;
    offering.video_on = true;
    h.system(Message::Engine(Update::Call(offering.clone())));
    assert!(!h.app().call.as_ref().unwrap().expanded, "outgoing video rings in the chip");
    assert!(h.has_text("Cancel", Scope::Window));
    let mut active = offering;
    active.phase = CallPhase::Active;
    active.since = Some(1_000);
    h.system(Message::Engine(Update::Call(active)));
    assert!(h.app().call.as_ref().unwrap().expanded, "the answered outgoing video call opens full screen");
}

#[test]
fn presence_refreshes_on_timer_and_follows_a_chat_rename() {
    let mut h = Harness::new();
    h.system(Message::Engine(Update::Link { state: Link::Open, qr: None }));
    h.click_text("Aarav Short", Scope::List);
    h.take_commands();

    // The 15-second timer re-subscribes the open chat.
    h.system(Message::PresenceRefresh);
    let sent = h.take_commands();
    assert!(matches!(&sent[..], [Command::Watch { chats }] if chats == &vec![SHORT_ID.to_owned()]), "{sent:?}");

    // Every fourth tick (a minute) also refreshes our availability and all recent chats.
    for _ in 0..2 {
        h.system(Message::PresenceRefresh);
        let sent = h.take_commands();
        assert!(!sent.iter().any(|c| matches!(c, Command::Presence { .. })), "ordinary ticks only refresh the open chat: {sent:?}");
    }
    h.system(Message::PresenceRefresh);
    let sent = h.take_commands();
    assert!(sent.iter().any(|c| matches!(c, Command::Presence { online: true })), "the minute tick re-announces availability: {sent:?}");
    assert!(
        sent.iter().any(|c| matches!(c, Command::Watch { chats } if chats.contains(&SHORT_ID.to_owned()) && chats.contains(&LONG_ID.to_owned()))),
        "the minute tick refreshes recent chats: {sent:?}"
    );

    // Presence moves with a LID-to-phone rename, and the new id is watched.
    h.system(Message::Engine(Update::Presence { chat: SHORT_ID.into(), online: true, typing: true, last_seen: None }));
    let pn = "919899999999@s.whatsapp.net";
    h.system(Message::Engine(Update::Changed { chats: false, in_chats: vec![], merged: vec![(SHORT_ID.into(), pn.into())] }));
    assert_eq!(h.thread_chat(), Some(pn));
    assert!(h.app().presence(pn).online && h.app().presence(pn).typing, "the live typing state follows the renamed chat");
    assert!(h.has_text("typing…", Scope::Window));
    let sent = h.take_commands();
    assert!(sent.iter().any(|c| matches!(c, Command::Watch { chats } if chats == &vec![pn.to_owned()])), "the renamed chat is subscribed under its new id: {sent:?}");

    // A repeated open (for example after the username arrives) refreshes
    // watches and own availability without blanking the visible presence.
    h.system(Message::Engine(Update::Link { state: Link::Open, qr: None }));
    assert!(h.app().presence(pn).typing, "repeated open keeps live presence");
    assert!(h.has_text("typing…", Scope::Window));
    let sent = h.take_commands();
    assert!(sent.iter().any(|c| matches!(c, Command::Presence { online: true })), "{sent:?}");
    assert!(sent.iter().any(|c| matches!(c, Command::Watch { chats } if chats.contains(&pn.to_owned()))), "{sent:?}");
}

#[test]
fn mentions_use_names_and_pinned_messages_have_a_bar_notice_and_cycle() {
    use crate::protocol::Event as BridgeEvent;
    let mut h = Harness::new();
    h.system(Message::Engine(Update::Link { state: Link::Open, qr: None }));
    h.take_commands();

    let apply = |h: &mut Harness, seq: i64, raw: String| {
        let event: BridgeEvent = serde_json::from_str(&raw).expect("bridge event");
        h.app.store.apply(seq, &event, 4_102_444_900).unwrap();
    };
    apply(&mut h, 930_001, format!(
        r#"{{"event":"messages","origin":"live","messages":[{{"id":"mention-1","chat":"{SHORT_ID}","sender":"{SHORT_ID}","senderName":"Aarav Short","fromMe":false,"ts":4102444900,"kind":"text","text":"@111 @222 PR reviewed","status":3,"mentions":[{{"id":"{SHORT_ID}","user":"111"}},{{"id":"{LONG_ID}","user":"222"}}]}}]}}"#
    ));
    apply(&mut h, 930_002, format!(
        r#"{{"event":"messages","origin":"live","messages":[{{"id":"pin-sys-1","chat":"{SHORT_ID}","sender":"{SHORT_ID}","senderName":"Aarav Short","fromMe":false,"ts":4102444901,"kind":"system","text":"pinned a message.","status":3}}]}}"#
    ));
    apply(&mut h, 930_003, format!(r#"{{"event":"mark","chat":"{SHORT_ID}","id":"short-002","pinned":true}}"#));
    h.system(Message::Engine(Update::Changed { chats: true, in_chats: vec![SHORT_ID.into()], merged: vec![] }));
    h.click_text("Aarav Short", Scope::List);

    // Mention placeholders are shown as the people's names, bold/green via rich words,
    // while the raw @numbers never show.
    assert!(h.has_text("@Aarav Short @Meera Long PR reviewed", Scope::Thread), "{}", h.diagnostics());
    assert!(!h.has_text("@111 @222 PR reviewed", Scope::Thread));
    assert!(h.has_text("Aarav Short pinned a message.", Scope::Thread), "{}", h.diagnostics());
    assert!(h.has_text("Aarav Short: short message 2", Scope::Window), "{}", h.diagnostics());
    assert_eq!(h.app().thread.as_ref().unwrap().pins.len(), 1);

    // Tapping the pinned bar jumps to that message.
    h.click_text("Aarav Short: short message 2", Scope::Window);
    assert_eq!(h.app().thread.as_ref().unwrap().lit.as_deref(), Some("short-002"));

    // A second pin joins the list and tapping cycles to it.
    apply(&mut h, 930_004, format!(r#"{{"event":"mark","chat":"{SHORT_ID}","id":"short-003","pinned":true}}"#));
    h.system(Message::Engine(Update::Changed { chats: false, in_chats: vec![SHORT_ID.into()], merged: vec![] }));
    assert_eq!(h.app().thread.as_ref().unwrap().pins.len(), 2);
    assert_eq!(h.app().thread.as_ref().unwrap().pin_at, 0, "the shown pin stays selected");
    h.click_text("Aarav Short: short message 2", Scope::Window);
    assert_eq!(h.app().thread.as_ref().unwrap().pin_at, 1);
    assert_eq!(h.app().thread.as_ref().unwrap().lit.as_deref(), Some("short-003"));
    assert!(h.has_text("You: short message 3", Scope::Window), "{}", h.diagnostics());

    // Unpinning removes the bar; the notice appears in the timeline.
    apply(&mut h, 930_005, format!(r#"{{"event":"mark","chat":"{SHORT_ID}","id":"short-002","pinned":false}}"#));
    apply(&mut h, 930_006, format!(r#"{{"event":"mark","chat":"{SHORT_ID}","id":"short-003","pinned":false}}"#));
    apply(&mut h, 930_007, format!(
        r#"{{"event":"messages","origin":"live","messages":[{{"id":"unpin-sys-1","chat":"{SHORT_ID}","sender":"{SHORT_ID}","senderName":"Aarav Short","fromMe":false,"ts":4102444902,"kind":"system","text":"unpinned a message.","status":3}}]}}"#
    ));
    h.system(Message::Engine(Update::Changed { chats: false, in_chats: vec![SHORT_ID.into()], merged: vec![] }));
    assert!(h.app().thread.as_ref().unwrap().pins.is_empty());
    assert!(!h.has_text("Aarav Short: short message 2", Scope::Window), "the pinned bar is gone");
    assert!(h.has_text("Aarav Short unpinned a message.", Scope::Thread), "{}", h.diagnostics());
}

#[test]
fn chat_list_context_menu_deletes_without_opening_and_bulk_delete_confirms() {
    let mut h = Harness::new();

    // Right-click a closed chat row: Delete chat, Clear chat, and Block are offered.
    h.right_click_text("Meera Long", Scope::List);
    for label in ["Delete chat", "Clear chat", "Block", "Mute always"] {
        assert!(h.has_text(label, Scope::Window), "chat menu should show {label:?}");
    }
    h.click_text("Delete chat", Scope::Window);
    assert!(
        matches!(&h.app().menu, Some(Menu::Sure { chat, what: Sure::Delete }) if chat == LONG_ID),
        "Delete chat should open targeted Sure::Delete dialog: {:?}",
        h.app().menu
    );
    h.click_text("Delete chat", Scope::Window);
    assert!(h.app().menu.is_none());
    let commands = h.take_commands();
    assert!(
        commands.iter().any(|c| matches!(c, Command::DeleteChat { chat } if chat == LONG_ID)),
        "confirming Delete chat should send Command::DeleteChat for {LONG_ID}: {commands:?}"
    );

    // Bulk delete selected chats asks for confirmation first.
    h.system(Message::Panel(Do::Select(true)));
    h.system(Message::Panel(Do::Tick(SHORT_ID.into())));
    h.system(Message::Panel(Do::Tick(LONG_ID.into())));
    h.system(Message::Panel(Do::Bulk(crate::ui::panels::Bulk::Delete)));
    assert!(
        matches!(&h.app().menu, Some(Menu::BulkDelete(ids)) if ids.len() == 2),
        "Bulk::Delete should open Menu::BulkDelete: {:?}",
        h.app().menu
    );
    assert!(h.has_text("Delete 2 chats?", Scope::Window));
    h.click_text("Delete", Scope::Window);
    assert!(h.app().menu.is_none());
    let commands = h.take_commands();
    let deleted: Vec<_> = commands
        .iter()
        .filter_map(|c| match c {
            Command::DeleteChat { chat } => Some(chat.as_str()),
            _ => None,
        })
        .collect();
    assert_eq!(deleted, vec![SHORT_ID, LONG_ID]);
}
