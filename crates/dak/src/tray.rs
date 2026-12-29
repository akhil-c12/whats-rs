//! Linux StatusNotifierItem (system tray) integration over D-Bus so WhatsApp
//! appears in the top-right bar like Telegram/Discord with Open and Quit actions.
use crate::engine::Update;
use std::collections::HashMap;
use tokio::sync::mpsc::UnboundedSender;
use zbus::zvariant::{OwnedValue, Value};

#[derive(Clone)]
struct TrayItem {
    tx: UnboundedSender<Update>,
}

#[zbus::interface(name = "org.kde.StatusNotifierItem")]
impl TrayItem {
    #[zbus(property)]
    fn category(&self) -> &str {
        "Communications"
    }

    #[zbus(property)]
    fn id(&self) -> &str {
        "whatsapp"
    }

    #[zbus(property)]
    fn title(&self) -> &str {
        "WhatsApp"
    }

    #[zbus(property)]
    fn status(&self) -> &str {
        "Active"
    }

    #[zbus(property)]
    fn icon_name(&self) -> &str {
        "whatsapp"
    }

    #[zbus(property)]
    fn icon_pixmap(&self) -> Vec<(i32, i32, Vec<u8>)> {
        let Ok(img) = ::image::load_from_memory(include_bytes!("../assets/icon-64.png")) else {
            return vec![];
        };
        let rgba = img.to_rgba8();
        let (w, h) = (rgba.width() as i32, rgba.height() as i32);
        let mut argb = Vec::with_capacity((w * h * 4) as usize);
        for px in rgba.pixels() {
            let [r, g, b, a] = px.0;
            argb.extend_from_slice(&[a, r, g, b]);
        }
        vec![(w, h, argb)]
    }

    #[zbus(property)]
    fn item_is_menu(&self) -> bool {
        false
    }

    #[zbus(property)]
    fn menu(&self) -> zbus::zvariant::ObjectPath<'_> {
        zbus::zvariant::ObjectPath::from_static_str_unchecked("/MenuBar")
    }

    fn activate(&self, _x: i32, _y: i32) {
        let _ = self.tx.send(Update::ShowWindow);
    }

    fn secondary_activate(&self, _x: i32, _y: i32) {
        let _ = self.tx.send(Update::ShowWindow);
    }
}

#[derive(Clone)]
struct TrayMenu {
    tx: UnboundedSender<Update>,
}

type MenuItem<'a> = (i32, HashMap<&'a str, Value<'a>>, Vec<Value<'a>>);

#[zbus::interface(name = "com.canonical.dbusmenu")]
impl TrayMenu {
    #[zbus(property)]
    fn version(&self) -> u32 {
        3
    }

    #[zbus(property)]
    fn text_direction(&self) -> &str {
        "ltr"
    }

    #[zbus(property)]
    fn status(&self) -> &str {
        "normal"
    }

    fn get_layout(
        &self,
        _parent_id: i32,
        _recursion_depth: i32,
        _property_names: Vec<String>,
    ) -> (u32, MenuItem<'_>) {
        let open = Value::from((
            1i32,
            HashMap::from([
                ("label", Value::from("Open WhatsApp")),
                ("enabled", Value::from(true)),
                ("visible", Value::from(true)),
            ]),
            Vec::<Value>::new(),
        ));
        let quit = Value::from((
            2i32,
            HashMap::from([
                ("label", Value::from("Quit WhatsApp")),
                ("enabled", Value::from(true)),
                ("visible", Value::from(true)),
            ]),
            Vec::<Value>::new(),
        ));
        let root = (
            0i32,
            HashMap::from([("children-display", Value::from("submenu"))]),
            vec![open, quit],
        );
        (1, root)
    }

    fn get_group_properties(
        &self,
        ids: Vec<i32>,
        _property_names: Vec<String>,
    ) -> Vec<(i32, HashMap<String, OwnedValue>)> {
        ids.into_iter()
            .filter_map(|id| {
                let label = match id {
                    1 => "Open WhatsApp",
                    2 => "Quit WhatsApp",
                    _ => return None,
                };
                let mut props = HashMap::new();
                props.insert("label".into(), OwnedValue::from(zbus::zvariant::Str::from(label)));
                props.insert("enabled".into(), OwnedValue::from(true));
                props.insert("visible".into(), OwnedValue::from(true));
                Some((id, props))
            })
            .collect()
    }

    fn event(&self, id: i32, event_id: &str, _data: Value<'_>, _timestamp: u32) {
        if event_id == "clicked" {
            match id {
                1 => {
                    let _ = self.tx.send(Update::ShowWindow);
                }
                2 => {
                    let _ = self.tx.send(Update::Quit);
                }
                _ => {}
            }
        }
    }

    fn event_group(&self, events: Vec<(i32, String, Value<'_>, u32)>) -> Vec<i32> {
        for (id, event_id, data, ts) in events {
            self.event(id, &event_id, data, ts);
        }
        vec![]
    }

    fn about_to_show(&self, _id: i32) -> bool {
        false
    }

    fn about_to_show_group(&self, _ids: Vec<i32>) -> (Vec<i32>, Vec<i32>) {
        (vec![], vec![])
    }
}

/// Starts the StatusNotifierItem service on a background thread.
pub fn spawn(tx: UnboundedSender<Update>) {
    std::thread::Builder::new()
        .name("tray".into())
        .spawn(move || {
            let Ok(rt) = tokio::runtime::Builder::new_current_thread().enable_all().build() else {
                return;
            };
            rt.block_on(async move {
                let name = format!("org.kde.StatusNotifierItem-{}-1", std::process::id());
                let Ok(conn) = zbus::connection::Builder::session()
                    .and_then(|b| b.name(name.as_str()))
                    .and_then(|b| b.serve_at("/StatusNotifierItem", TrayItem { tx: tx.clone() }))
                    .and_then(|b| b.serve_at("/MenuBar", TrayMenu { tx }))
                    .map(|b| b.build())
                else {
                    return;
                };
                let Ok(conn) = conn.await else {
                    return;
                };
                let _ = conn
                    .call_method(
                        Some("org.kde.StatusNotifierWatcher"),
                        "/StatusNotifierWatcher",
                        Some("org.kde.StatusNotifierWatcher"),
                        "RegisterStatusNotifierItem",
                        &(name.as_str(),),
                    )
                    .await;
                std::future::pending::<()>().await;
            });
        })
        .ok();
}
