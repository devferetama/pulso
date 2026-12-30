//! The panel runs in its own process, so closing it gives back all the memory of its graphics.
//! The background process collects the data and sends it through the panel's standard input, one
//! JSON line per message; the panel answers the same way through its standard output.
use crate::model::{Settings, Snapshot};
use serde::{Deserialize, Serialize};
use std::io::{BufRead, BufReader, BufWriter, Write};
use std::process::{Command, Stdio};
use std::sync::mpsc::{SyncSender, sync_channel};

pub const PANEL_ARG: &str = "--panel";

#[derive(Serialize, Deserialize, Default)]
#[serde(default)]
pub struct ToPanel {
    /// Only in the first message.
    pub history: Option<Vec<Vec<Option<f32>>>>,
    pub snap: Option<Snapshot>,
    /// Only when they changed outside the panel.
    pub settings: Option<Settings>,
    pub focus: bool,
    pub light: bool,
    pub last_closed: bool,
    /// Version waiting for the panel to be closed.
    pub update: Option<String>,
    /// What the panel itself uses of the GPU, in percent.
    pub gpu: f32,
}

#[derive(Serialize, Deserialize)]
pub enum FromPanel {
    Settings(Settings),
    Closing,
}

pub enum Event {
    Said(FromPanel),
    Ended,
}

pub struct Link {
    pub pid: u32,
    tx: SyncSender<ToPanel>,
}

impl Link {
    /// Starts the panel. `on_event` runs in other threads; `Ended` is always the last one.
    pub fn open(first: ToPanel, on_event: impl Fn(Event) + Send + 'static) -> std::io::Result<Self> {
        let mut child = Command::new(std::env::current_exe()?)
            .arg(PANEL_ARG)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()?;
        let (Some(to), Some(from)) = (child.stdin.take(), child.stdout.take()) else {
            return Err(std::io::ErrorKind::BrokenPipe.into());
        };
        let pid = child.id();
        // A panel that stops reading only blocks this thread, never the taskbar meters.
        let (tx, rx) = sync_channel::<ToPanel>(4);
        std::thread::spawn(move || {
            let mut to = BufWriter::new(to);
            for message in std::iter::once(first).chain(rx) {
                let sent = serde_json::to_writer(&mut to, &message).is_ok()
                    && to.write_all(b"\n").is_ok()
                    && to.flush().is_ok();
                if !sent {
                    break;
                }
            }
        });
        std::thread::spawn(move || {
            for line in BufReader::new(from).lines().map_while(Result::ok) {
                if let Ok(said) = serde_json::from_str(&line) {
                    on_event(Event::Said(said));
                }
            }
            let _ = child.wait();
            on_event(Event::Ended);
        });
        Ok(Self { pid, tx })
    }

    /// Never waits; false when the panel is behind and the message was dropped.
    pub fn send(&self, message: ToPanel) -> bool {
        self.tx.try_send(message).is_ok()
    }
}

/// From the panel to the background process.
pub fn say(message: &FromPanel) {
    if let Ok(mut line) = serde_json::to_vec(message) {
        line.push(b'\n');
        let mut out = std::io::stdout().lock();
        let _ = out.write_all(&line).and_then(|()| out.flush());
    }
}
