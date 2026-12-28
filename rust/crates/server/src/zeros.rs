//! `/download/{МБ}`: пустые данные, по ним приложения меряют скорость сети от сервера до себя.

use std::io;
use std::sync::Arc;
use std::time::SystemTime;
use ts_http::{Chunk, Meta, Request, Response, Source, content};

/// 1 ТБ; больше не просит ни одно приложение.
const MAX_MB: u64 = 1 << 20;

struct Zeros(Arc<[u8]>);

impl Source for Zeros {
    fn next(&mut self, _: u64) -> io::Result<Chunk> {
        Ok(Chunk::Memory { data: self.0.clone(), at: 0, len: self.0.len() }) // лишнее сервер отрежет сам
    }
}

pub fn download(r: &Request, size: &str) -> Response {
    // На негодный размер TorrServer отвечает пустым 200.
    let Some(mb) = size.parse::<u64>().ok().filter(|n| *n <= MAX_MB) else { return Response::new(200) };
    let resp = Response::new(200).with("Content-Type", ts_http::mime::OTHER);
    let meta = Meta { len: mb << 20, etag: String::new(), modified: now() };
    let open = |_| Ok::<_, std::convert::Infallible>(Box::new(Zeros(vec![0; 256 << 10].into())) as Box<dyn Source>);
    content(r, resp, &meta, open).unwrap_or_else(|e| match e {})
}

pub fn now() -> u64 {
    SystemTime::now().duration_since(SystemTime::UNIX_EPOCH).map_or(0, |d| d.as_secs())
}
