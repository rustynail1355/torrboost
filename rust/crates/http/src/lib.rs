//! Небольшой сервер HTTP/1.1: поток на соединение, пределы на всё, что присылает клиент,
//! и отдача файла без копирования через память. О раздачах и настройках не знает.

mod conn;
mod content;
mod message;
pub mod mime;
mod secret;
mod server;

pub use content::{Meta, content};
pub use message::{Body, Chunk, Refusal, Request, Response, Source, unescape};
pub use secret::{Cipher, Secret};
pub use server::{Handler, Limits, Server, last_answer};
