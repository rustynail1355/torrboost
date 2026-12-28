//! `/files/…`: папка с диска, список и сами файлы, как `http.FileServer` в Go. Список разбирает
//! приложение на телевизоре, поэтому разметка та же.

use std::fs::{self, File};
use std::io::{self, ErrorKind};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::UNIX_EPOCH;
use ts_http::{Chunk, Meta, Request, Response, Source, content, mime};

const PIECE: u64 = 1 << 20;

struct Disk {
    file: Arc<File>,
    at: u64,
}

impl Source for Disk {
    fn next(&mut self, max: u64) -> io::Result<Chunk> {
        let len = max.min(PIECE);
        // Файл укоротили, пока его отдавали.
        if self.at + len > self.file.metadata()?.len() {
            return Err(ErrorKind::UnexpectedEof.into());
        }
        let at = self.at;
        self.at += len;
        Ok(Chunk::File { file: self.file.clone(), at, len: len as usize })
    }
}

/// `path` — уже раскодированный, без `/files/`. `dir` — папка настроек.
pub fn file(r: &Request, folder: &Path, dir: &Path, path: &str) -> Response {
    let Some(full) = inside(folder, dir, path) else { return Response::new(404) };
    // Страница или картинка с диска не должна действовать от имени сервера.
    let closed = Response::new(200).with("X-Content-Type-Options", "nosniff").with("Content-Security-Policy", "sandbox allow-downloads");
    let Ok(m) = fs::metadata(&full) else { return Response::new(404) };
    if m.is_dir() {
        if !path.is_empty() && !path.ends_with('/') {
            let to = format!("{}/", path.rsplit('/').next().unwrap_or_default());
            return Response { code: 301, ..closed.with("Location", to) };
        }
        return match list(&full) {
            Ok(page) => closed.with("Content-Type", "text/html; charset=utf-8").bytes(page.into()),
            Err(_) => Response::new(500),
        };
    }
    if !m.is_file() || path.ends_with('/') {
        return Response::new(404);
    }
    let modified = m.modified().ok().and_then(|t| t.duration_since(UNIX_EPOCH).ok()).map_or(0, |d| d.as_secs());
    let meta = Meta { len: m.len(), etag: String::new(), modified };
    let open = |at| File::open(&full).map(|f| Box::new(Disk { file: Arc::new(f), at }) as Box<dyn Source>);
    // На паузе телевизор не читает часами.
    content(r, closed.with("Content-Type", mime::of(path)).patient(), &meta, open).unwrap_or_else(|_| Response::new(500))
}

/// Место на диске. `None` — его нет, оно выше папки или в папке настроек.
fn inside(folder: &Path, dir: &Path, path: &str) -> Option<PathBuf> {
    let mut full = folder.to_path_buf();
    for part in path.split('/').filter(|p| !p.is_empty()) {
        if !ts_sys::plain_name(part) {
            return None;
        }
        full.push(part);
    }
    // Ссылки внутри папки поставил её хозяин, они работают; в настройки не ведёт и ссылка.
    let real = full.canonicalize().ok()?;
    let dir = dir.canonicalize().ok()?;
    // Папка настроек бывает подключена и по второму пути, поэтому сравниваем не только пути.
    (!real.starts_with(&dir) && !real.ancestors().any(|p| ts_sys::same_file(p, &dir))).then_some(full)
}

fn list(dir: &Path) -> io::Result<String> {
    let mut all = vec![];
    for e in fs::read_dir(dir)? {
        let e = e?;
        let mut name = e.file_name().to_string_lossy().into_owned();
        let kind = e.file_type()?;
        if kind.is_dir() || kind.is_symlink() && e.path().is_dir() {
            name.push('/');
        }
        all.push(name);
    }
    all.sort_unstable();
    let mut out = String::from("<!doctype html>\n<meta name=\"viewport\" content=\"width=device-width\">\n<pre>\n");
    for name in all {
        out.push_str(&format!("<a href=\"{}\">{}</a>\n", link(&name), text(&name)));
    }
    out.push_str("</pre>\n");
    Ok(out)
}

/// Имя как адрес, теми же знаками, что `url.URL` в Go.
fn link(name: &str) -> String {
    // Двоеточие в начале адреса сошло бы за схему.
    let mut out = String::from(if name.contains(':') { "./" } else { "" });
    for b in name.bytes() {
        if b.is_ascii_alphanumeric() || b"-_.~$&+,/:;=@".contains(&b) { out.push(b as char) } else { out.push_str(&format!("%{b:02X}")) }
    }
    out
}

fn text(s: &str) -> String {
    s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;").replace('"', "&#34;").replace('\'', "&#39;")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names() {
        assert_eq!((&*link("а b\"<&>.mkv"), &*text("\"<&>'")), ("%D0%B0%20b%22%3C&%3E.mkv", "&#34;&lt;&amp;&gt;&#39;"));
        assert_eq!(link("javascript:x"), "./javascript:x");
    }

    #[test]
    fn only_the_folder() {
        let root = std::env::temp_dir().join(format!("ts-msx-files-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let (folder, conf) = (root.join("v"), root.join("v/cfg"));
        fs::create_dir_all(folder.join("под")).unwrap();
        fs::create_dir_all(&conf).unwrap();
        for f in ["v/a.txt", "v/под/б.txt", "v/cfg/secrets.json", "рядом.txt"] {
            fs::write(root.join(f), "1").unwrap();
        }
        for (path, ok) in [
            ("", true),
            ("a.txt", true),
            ("под/б.txt", true),
            ("под//б.txt", true),
            ("нет", false),
            ("../рядом.txt", false),
            ("под/../../рядом.txt", false),
            ("..\\рядом.txt", false),
            ("a.txt:x", false),
            ("cfg::$INDEX_ALLOCATION/secrets.json", false),
            ("cfg", false),
            ("cfg/secrets.json", false),
            ("./a.txt", false),
            ("a\0.txt", false),
        ] {
            assert_eq!(inside(&folder, &conf, path).is_some(), ok, "{path:?}");
        }
        // папка настроек целиком и папка выше неё
        assert!(inside(&conf, &conf, "").is_none() && inside(&root, &conf, "v/cfg/secrets.json").is_none());
        let page = list(&folder).unwrap();
        assert!(page.ends_with(
            "<pre>\n<a href=\"a.txt\">a.txt</a>\n<a href=\"cfg/\">cfg/</a>\n<a href=\"%D0%BF%D0%BE%D0%B4/\">под/</a>\n</pre>\n"
        ));
        fs::remove_dir_all(&root).unwrap();
    }
}
