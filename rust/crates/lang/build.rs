//! Вкладывает в программу языковые файлы из `rust/lang`. Новый файл попадает в неё сам.

#[path = "src/file.rs"]
mod file;

fn main() {
    let dir = std::path::Path::new("../../lang");
    println!("cargo:rerun-if-changed=../../lang");
    let mut all = vec![];
    for f in std::fs::read_dir(dir).unwrap().map(|f| f.unwrap().path()) {
        let name = f.file_name().unwrap().to_string_lossy().into_owned();
        let Some(code) = name.strip_suffix(".txt").filter(|c| file::is_code(c)) else { continue };
        let src = std::fs::read(&f).unwrap();
        let src = String::from_utf8(src).unwrap_or_else(|_| panic!("lang/{name}: сохраните файл в UTF-8 / save the file as UTF-8"));
        let (lines, bad) = file::parse(&src);
        assert!(bad.is_empty(), "lang/{name}: строки {bad:?} не вида «имя = текст» / lines {bad:?} are not \"name = text\"");
        all.push((code.to_string(), lines));
    }
    all.sort_by(|a, b| a.0.cmp(&b.0));
    let mut out = String::new();
    let mut table = |name: &str, one: &dyn Fn(&[file::Line]) -> String, kind: &str, skip: &[&str]| {
        out += &format!("pub static {name}: &[(&str, {kind})] = &[\n");
        for (code, lines) in all.iter().filter(|(c, _)| !skip.contains(&c.as_str())) {
            out += &format!("({code:?}, {}),\n", one(lines));
        }
        out += "];\n";
    };
    let title = |l: &[file::Line]| {
        let name = l.iter().find(|l| l.section == "language" && l.key == "name");
        format!("{:?}", name.expect("нет [language] name / no [language] name").text)
    };
    table("NAMES", &title, "&str", &[]);
    table("PAGES", &|l| format!("{:?}", file::page(l).to_string()), "&str", &[]);
    // Русский и английский уже лежат в самой странице.
    table("MORE_PAGES", &|l| format!("{:?}", file::page(l).to_string()), "&str", &["en", "ru"]);
    for (name, section) in [("BOT", "bot"), ("WINDOWS", "windows"), ("HELP", "help"), ("ERRORS", "errors")] {
        let one = |l: &[file::Line]| {
            let l = l.iter().filter(|l| l.section == section).map(|l| format!("({:?}, {:?}),", l.key, l.text));
            format!("&[{}]", l.collect::<String>())
        };
        table(name, &one, "&[(&str, &str)]", &[]);
    }
    let to = std::path::PathBuf::from(std::env::var_os("OUT_DIR").unwrap());
    std::fs::write(to.join("texts.rs"), out).unwrap();
}
