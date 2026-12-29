use super::View;
use std::io;

pub const HAS: bool = false;

pub enum Tray {}

impl Tray {
    pub fn new(_: &str, _: Box<dyn Fn() -> View + Send>, _: Box<dyn Fn(u16) + Send>) -> io::Result<Tray> {
        Err(io::ErrorKind::Unsupported.into())
    }

    pub fn refresh(&self) {
        match *self {}
    }
}

pub fn knock(_: &str) -> bool {
    false
}

pub fn clicked() -> bool {
    false
}

pub fn hide_console() {}

pub fn alert(_: &str, _: &str) {}

pub fn language() -> String {
    String::new()
}

pub fn autostart(_: &str, _: &str) -> bool {
    false
}

pub fn set_autostart(_: &str, _: Option<&str>) -> io::Result<()> {
    Err(io::ErrorKind::Unsupported.into())
}
