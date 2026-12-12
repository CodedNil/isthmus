//! Android's server form, drawn with the same GPU UI as the floor plan.
use crate::{
    client::connection::{self, Connection, ConnectionStatus, Destination},
    protocol::{decode, encode, socket::access_token},
    render::{
        Frame,
        overlay::{draw_text, fit_line, history},
    },
};
use isthmus_2d::prelude::*;
use serde::{Deserialize, Serialize};
use std::{
    env, fs, io,
    path::{Path, PathBuf},
};

const KEYS: [[&str; 4]; 3] = [
    ["1234567890", "qwertyuiop", "asdfghjkl:", "zxcvbnm./-"],
    ["1234567890", "QWERTYUIOP", "ASDFGHJKL:", "ZXCVBNM./-"],
    ["!@#$%^&*()", "_+=[]{}<>?", "~`|\\;:'\",.", "-/"],
];

#[derive(Default, Deserialize, Serialize)]
struct Settings {
    address: String,
    token: String,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Form {
    Hidden,
    Editing,
    Connecting,
}

pub struct ServerSetup {
    path: Option<PathBuf>,
    managed: Option<String>,
    settings: Settings,
    editing_token: bool,
    keys: usize,
    form: Form,
    pub revision: u64,
    status: String,
    was_online: bool,
}

impl ServerSetup {
    pub fn new(directory: Option<&Path>) -> Self {
        let path = directory.map(|path| path.join("server.postcard"));
        let settings: Settings = path
            .as_ref()
            .and_then(|path| fs::read(path).ok())
            .and_then(|bytes| decode(&bytes).ok())
            .unwrap_or_default();
        let managed = env::var("LARES_SERVER_ADDR").ok().filter(|address| !address.trim().is_empty());
        Self {
            path,
            form: if managed.is_none() && settings.address.is_empty() { Form::Editing } else { Form::Hidden },
            managed,
            settings,
            status: String::new(),
            revision: 0,
            editing_token: false,
            keys: 0,
            was_online: false,
        }
    }

    pub fn is_open(&self) -> bool {
        self.form != Form::Hidden
    }

    pub fn subscribe(&mut self) -> Connection {
        let managed = self.managed.is_some();
        let address = self.managed.as_deref().unwrap_or(&self.settings.address).trim();
        let destination = if address.is_empty() {
            None
        } else {
            match self.destination(address) {
                Ok(destination) => Some(destination),
                Err(error) => {
                    self.form = if managed { Form::Hidden } else { Form::Editing };
                    self.status = error.to_string();
                    tracing::warn!(%error, "Could not configure the Lares server connection");
                    None
                }
            }
        };
        connection::spawn(destination, managed)
    }

    fn destination(&self, address: &str) -> io::Result<Destination> {
        let token = access_token()?.or_else(|| {
            (!self.settings.token.is_empty() && self.managed.is_none()).then(|| self.settings.token.clone())
        });
        Destination::new(address, token)
    }

    pub fn sync(&mut self, connection: &mut Connection) -> bool {
        if !connection.status.has_changed().unwrap_or_default() {
            return false;
        }
        let status = connection.status.borrow_and_update().clone();
        if self.managed.is_some() {
            return false;
        }
        match status {
            ConnectionStatus::Failed(error) => {
                self.form = Form::Editing;
                let message = if self.was_online { "Connection lost" } else { "Could not connect" };
                self.status = format!("{message} · {error}");
            }
            ConnectionStatus::Online => {
                self.form = Form::Hidden;
                self.was_online = true;
                self.status.clear();
                if let Some(path) = &self.path
                    && let Err(error) = self.save(path)
                {
                    tracing::warn!(%error, "Could not save the Lares server settings");
                }
            }
            ConnectionStatus::Connecting | ConnectionStatus::Waiting => return false,
        }
        self.revision += 1;
        true
    }

    fn save(&self, path: &Path) -> io::Result<()> {
        let previous = fs::read(path).ok();
        let bytes = encode(&self.settings)?;
        if previous.as_deref() != Some(&bytes) {
            let temp = path.with_extension("tmp");
            fs::write(&temp, bytes)?;
            fs::rename(temp, path)?;
        }
        Ok(())
    }

    pub fn submit(&mut self, connection: &Connection) {
        if self.form == Form::Connecting {
            return;
        }
        self.revision += 1;
        match self.destination(self.settings.address.trim()) {
            Ok(destination) => {
                self.form = Form::Connecting;
                self.status.clear();
                connection.connect(destination);
            }
            Err(error) => self.status = error.to_string(),
        }
    }

    pub fn tap(&mut self, viewport: Vec2, point: Vec2, connection: &Connection) {
        if self.form == Form::Connecting {
            return;
        }
        self.revision += 1;
        let layout = Layout::new(viewport);
        if layout.row(1).contains(point) {
            self.editing_token = false;
        } else if layout.row(2).contains(point) {
            self.editing_token = true;
        } else if layout.row(3).contains(point) {
            self.submit(connection);
        } else if layout.row(8).contains(point) {
            let position = layout.row(8).uv(point).x;
            if position < 0.25 {
                self.keys = usize::from(self.keys != 1);
            } else if position < 0.5 {
                self.keys = if self.keys == 2 { 0 } else { 2 };
            } else if position < 0.75 {
                self.edit('\u{8}');
            } else {
                self.field().clear();
            }
        } else {
            for (row, keys) in KEYS[self.keys].into_iter().enumerate() {
                for (column, key) in keys.chars().enumerate() {
                    if layout.key(row, column).contains(point) {
                        self.edit(key);
                        return;
                    }
                }
            }
        }
    }

    pub fn edit(&mut self, character: char) {
        if self.form == Form::Connecting {
            return;
        }
        self.revision += 1;
        let limit = if self.editing_token { 1024 } else { 256 };
        let field = self.field();
        if character == '\u{8}' {
            field.pop();
        } else if character.is_ascii_graphic() && field.len() < limit {
            field.push(character);
        }
    }

    const fn field(&mut self) -> &mut String {
        if self.editing_token { &mut self.settings.token } else { &mut self.settings.address }
    }

    pub fn draw(&self, frame: &mut Frame<'_>, viewport: Vec2) {
        let layout = Layout::new(viewport);
        let tint = vec4(0.93, 0.98, 0.96, 1.0);
        let accent = vec4(0.48, 0.92, 0.79, 1.0);
        let font = layout.height * 0.34;
        let label = |frame: &mut Frame<'_>, rect: Rect, text: &str, color| {
            draw_text(frame, fit_line(text, font, 650.0, rect.size().x * 0.93).centered(rect.center()), color);
        };
        history::panel(frame, layout.panel, 1.0);
        let title = if self.form == Form::Connecting {
            "Connecting to Lares…"
        } else if self.status.is_empty() {
            "Connect to your Lares server"
        } else {
            &self.status
        };
        label(frame, layout.row(0), title, tint);
        for (row, text, selected) in [
            (
                1,
                if self.settings.address.is_empty() {
                    "Server address or wss:// URL".into()
                } else {
                    self.settings.address.clone()
                },
                !self.editing_token,
            ),
            (
                2,
                if self.settings.token.is_empty() {
                    "Access token".into()
                } else {
                    "•".repeat(self.settings.token.len().min(28))
                },
                self.editing_token,
            ),
        ] {
            let rect = layout.row(row).expanded(-layout.height * 0.08);
            history::panel(frame, rect, if selected { 1.0 } else { 0.62 });
            label(frame, rect, &text, if selected { accent } else { tint });
        }
        let connect = layout.row(3).expanded(-layout.height * 0.12);
        history::panel(frame, connect, 1.0);
        label(frame, connect, if self.form == Form::Connecting { "Connecting…" } else { "Connect" }, accent);
        for (row, keys) in KEYS[self.keys].into_iter().enumerate() {
            for (column, key) in keys.chars().enumerate() {
                let rect = layout.key(row, column);
                history::panel(frame, rect, 0.80);
                label(frame, rect, key.encode_utf8(&mut [0; 4]), tint);
            }
        }
        let row = layout.row(8);
        let width = row.size().x / 4.0;
        for (index, text) in ["Shift", "Symbols", "Backspace", "Clear"].into_iter().enumerate() {
            let center = vec2(row.min.x + (index as f32 + 0.5) * width, row.center().y);
            let rect = Rect::from_center_size(center, vec2(width, layout.height)).expanded(-layout.height * 0.06);
            history::panel(frame, rect, 0.80);
            label(frame, rect, text, tint);
        }
    }
}

struct Layout {
    panel: Rect,
    height: f32,
}

impl Layout {
    fn new(viewport: Vec2) -> Self {
        let width = (viewport.x * 0.93).min(viewport.y * 1.8);
        let height = (viewport.y * 0.104).min(width * 0.115);
        let panel = Rect::from_center_size(viewport * 0.5, vec2(width, height * 9.0));
        Self { panel, height }
    }

    fn row(&self, row: usize) -> Rect {
        let top = self.panel.min.y + row as f32 * self.height;
        Rect::new(vec2(self.panel.min.x, top), vec2(self.panel.max.x, top + self.height))
    }

    fn key(&self, row: usize, column: usize) -> Rect {
        let row = self.row(row + 4);
        let width = row.size().x * 0.1;
        let center = vec2(row.min.x + (column as f32 + 0.5) * width, row.center().y);
        Rect::from_center_size(center, vec2(width, self.height)).expanded(-self.height * 0.06)
    }
}
