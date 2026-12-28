use std::io::{self, IoSlice};
use std::path::Path;

pub enum Mount {}

impl Mount {
    pub fn new(_: &Path) -> Result<(Mount, bool), String> {
        Err("папка с раздачами бывает только в Linux; здесь подойдёт сетевая папка, модуль webdav".into())
    }

    pub fn next(&self, _: &mut [u8]) -> io::Result<Option<usize>> {
        match *self {}
    }

    pub fn send(&self, _: &[IoSlice]) -> io::Result<()> {
        match *self {}
    }

    pub fn stop(&self) {
        match *self {}
    }

    pub fn owner(&self) -> (u32, u32) {
        match *self {}
    }
}
