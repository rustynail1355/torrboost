//! Сжимает инструкцию из `docs` и собирает веб-страницу из `page/`: один HTML со стилями, сценарием и двумя языками внутри, уже
//! сжатый. Сервер на ходу ничего не сжимает и не собирает.

fn main() {
    println!("cargo:rerun-if-changed=page");
    #[cfg(feature = "web")]
    page();
    #[cfg(feature = "web")]
    manual();
}

#[cfg(feature = "web")]
fn page() {
    use sha2::{Digest, Sha256};
    let read = |f: &str| std::fs::read_to_string(format!("page/{f}")).unwrap_or_else(|e| panic!("page/{f}: {e}")).replace("\r\n", "\n");
    // Вкладка «Загрузки» — перед запуском страницы.
    let (run, app) = ("lang().then(mods).then(route);", read("app.js"));
    assert_eq!(app.matches(run).count(), 1, "page/app.js: нет строки запуска, вкладка «Загрузки» не войдёт");
    let app = app.replacen(run, &(read("downloads.js") + run), 1);
    // Короткий язык первым: так сжатие находит в длинном больше повторов.
    let js = format!("\"use strict\";(function(){{\nvar LANG={{en:{},ru:{}}};\n{}}})();", ts_lang::page("en"), ts_lang::page("ru"), app);
    // По этой сумме браузер узнаёт наш сценарий и не выполняет никакой другой.
    let sum = base64(&Sha256::digest(&js));
    let html = read("index.html").replacen("/*CSS*/", &(read("app.css") + &read("downloads.css")), 1).replacen("/*JS*/", &js, 1);
    pack("page.html", &html);
    std::fs::write(out().join("script.sha256"), sum).unwrap();
}

/// Инструкция: один текст для GitHub, страницы и ИИ-помощников.
#[cfg(feature = "web")]
fn manual() {
    for f in ["manual.md", "manual.ru.md", "llms.txt"] {
        let path = format!("../../docs/{f}");
        println!("cargo:rerun-if-changed={path}");
        pack(f, &std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("{path}: {e}")).replace("\r\n", "\n"));
    }
}

#[cfg(feature = "web")]
fn out() -> std::path::PathBuf {
    std::env::var_os("OUT_DIR").unwrap().into()
}

/// Тот же gzip, но подобранный тщательнее: на 6 % меньше обычного. Сжимаем один раз при сборке.
#[cfg(feature = "web")]
fn pack(name: &str, text: &str) {
    let mut gz = vec![];
    zopfli::compress(Default::default(), zopfli::Format::Gzip, text.as_bytes(), &mut gz).unwrap();
    std::fs::write(out().join(format!("{name}.gz")), gz).unwrap();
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
