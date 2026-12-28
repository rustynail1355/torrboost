//! Собирает веб-страницу из `page/`: один HTML со стилями, сценарием и двумя языками внутри, уже
//! сжатый. Сервер на ходу ничего не сжимает и не собирает.

fn main() {
    println!("cargo:rerun-if-changed=page");
    #[cfg(feature = "web")]
    page();
}

#[cfg(feature = "web")]
fn page() {
    use sha2::{Digest, Sha256};
    let read = |f: &str| std::fs::read_to_string(format!("page/{f}")).unwrap_or_else(|e| panic!("page/{f}: {e}")).replace("\r\n", "\n");
    let lang = |f: &str| serde_json::from_str::<serde_json::Value>(&read(f)).unwrap_or_else(|e| panic!("page/{f}: {e}")).to_string();
    // Короткий язык первым: так сжатие находит в длинном больше повторов.
    let js = format!("\"use strict\";(function(){{\nvar LANG={{en:{},ru:{}}};\n{}}})();", lang("en.json"), lang("ru.json"), read("app.js"));
    // По этой сумме браузер узнаёт наш сценарий и не выполняет никакой другой.
    let sum = base64(&Sha256::digest(&js));
    let html = read("index.html").replacen("/*CSS*/", &read("app.css"), 1).replacen("/*JS*/", &js, 1);
    // Тот же gzip, но подобранный тщательнее: на 6 % меньше обычного. Сжимаем один раз при сборке.
    let mut gz = vec![];
    zopfli::compress(Default::default(), zopfli::Format::Gzip, html.as_bytes(), &mut gz).unwrap();
    let out = std::path::PathBuf::from(std::env::var_os("OUT_DIR").unwrap());
    std::fs::write(out.join("page.html.gz"), gz).unwrap();
    std::fs::write(out.join("script.sha256"), sum).unwrap();
}

#[cfg(feature = "web")]
fn base64(b: &[u8]) -> String {
    const ABC: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let four = |c: &[u8]| {
        let n = c.iter().fold(0u32, |n, b| n << 8 | *b as u32) << (8 * (3 - c.len()));
        (0..4).map(|i| if i > c.len() { '=' } else { ABC[(n >> (18 - 6 * i)) as usize & 63] as char }).collect::<String>()
    };
    b.chunks(3).map(four).collect()
}
