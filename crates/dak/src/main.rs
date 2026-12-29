#![cfg_attr(any(not(debug_assertions), feature = "preview"), windows_subsystem = "windows")]
use dak::{engine, platform, store::Store, ui};
use tokio::sync::mpsc::unbounded_channel;

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let background = std::env::args().any(|a| a == "--background" || a == "--minimized");
    let data = platform::data_dir();
    std::fs::create_dir_all(&data)?;
    #[cfg(unix)]
    let sock_path = data.join("show.sock");
    // Two copies on one login would knock each other offline.
    let lock = std::fs::File::create(data.join("lock"))?;
    if lock.try_lock().is_err() {
        #[cfg(unix)]
        if !background {
            if let Ok(mut stream) = std::os::unix::net::UnixStream::connect(&sock_path) {
                use std::io::Write;
                let _ = stream.write_all(b"show\n");
            }
        }
        return Ok(());
    }
    platform::register();
    let db = data.join("dak.db");
    let (writer, reader) = (Store::open(&db)?, Store::open(&db)?);
    let (ui_tx, ui_rx) = unbounded_channel();
    #[cfg(unix)]
    {
        let _ = std::fs::remove_file(&sock_path);
        if let Ok(listener) = std::os::unix::net::UnixListener::bind(&sock_path) {
            let show_tx = ui_tx.clone();
            std::thread::Builder::new().name("activate".into()).spawn(move || {
                for conn in listener.incoming().flatten() {
                    drop(conn);
                    if show_tx.send(engine::Update::ShowWindow).is_err() {
                        break;
                    }
                }
            })?;
        }
    }
    #[cfg(target_os = "linux")]
    dak::tray::spawn(ui_tx.clone());
    let (command_tx, command_rx) = unbounded_channel();
    let config = engine::Config::locate(data.clone());
    let tidy_data = data.clone();
    std::thread::spawn(move || dak::bundle::tidy(&tidy_data));
    let engine = std::thread::Builder::new().name("engine".into()).spawn(move || engine::run(config, writer, ui_tx, command_rx))?;
    let result = ui::run(reader, command_tx.clone(), ui_rx, background);
    let _ = command_tx.send(engine::Command::Shutdown);
    let _ = engine.join();
    #[cfg(unix)]
    let _ = std::fs::remove_file(&sock_path);
    drop(lock);
    Ok(result?)
}
