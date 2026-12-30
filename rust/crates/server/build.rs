//! Образец настроек внутри программы и сведения о ней для Windows: значок, а также имя, номер и лицензия во вкладке «Подробно» свойств `torrserver.exe`.
//! Без них SignPath файл не подпишет, а Windows и антивирусы видят безымянную программу.
use std::{env, fs, path::PathBuf, process::Command};

/// Образец на каждом языке: ключ для `MINI`, исходник, имя готового.
const FULL: [(&str, &str, &str); 2] =
    [("en", "../../torrserver.conf.example", "sample.conf"), ("ru", "../../torrserver.conf.ru.example", "sample.ru.conf")];
/// Печатает образец Mini и для Docker, поэтому они не разойдутся.
const MINI: &str = "../../docker/image/mini-conf.sh";

/// Образец настроек, тот же, что в образе Docker: им заменяется пустой `torrserver.conf`.
fn sample() {
    println!("cargo:rerun-if-changed={MINI}");
    for (lang, from, to) in FULL {
        println!("cargo:rerun-if-changed={from}");
        let text = if env::var_os("CARGO_FEATURE_FULL").is_some() {
            fs::read(from).unwrap_or_else(|e| panic!("{from}: {e}"))
        } else {
            let made = Command::new("sh").args([MINI, lang]).output().unwrap_or_else(|e| panic!("{MINI}: {e}"));
            assert!(made.status.success() && !made.stdout.is_empty(), "{MINI} не сработал");
            made.stdout
        };
        fs::write(PathBuf::from(env::var_os("OUT_DIR").unwrap()).join(to), text).unwrap();
    }
}

/// Откуда берётся новая версия и чьей подписи верить. Переменные — только для проверок на поддельном сервере
/// выпусков: `release.sh` такую сборку не возьмёт.
fn update() {
    const KEYS: &str = "../../update-keys.txt";
    println!("cargo:rerun-if-changed={KEYS}");
    println!("cargo:rerun-if-changed=../../Cargo.toml");
    println!("cargo:rerun-if-env-changed=TS_UPDATE_SITE");
    println!("cargo:rerun-if-env-changed=TS_UPDATE_KEYS");
    let read = |f: &str| fs::read_to_string(f).unwrap_or_else(|e| panic!("{f}: {e}"));
    let site = env::var("TS_UPDATE_SITE").unwrap_or_else(|_| {
        let all = read("../../Cargo.toml");
        let repo = all.lines().find_map(|l| l.strip_prefix("repository = \"")?.strip_suffix('"')).expect("в Cargo.toml нет repository");
        format!("{repo}/releases")
    });
    let keys = env::var("TS_UPDATE_KEYS").unwrap_or_else(|_| read(KEYS));
    let keys: Vec<&str> = keys.lines().map(|l| l.split('#').next().unwrap_or("").trim()).filter(|l| !l.is_empty()).collect();
    println!("cargo:rustc-env=UPDATE_SITE={site}");
    println!("cargo:rustc-env=UPDATE_KEYS={}", keys.join(" "));
}

fn main() {
    sample();
    update();
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-changed=torrserver.ico");
    println!("cargo:rerun-if-env-changed=TS_VERSION");
    let var = |k: &str| env::var(k).unwrap_or_default();
    if var("CARGO_CFG_TARGET_OS") != "windows" || var("CARGO_CFG_TARGET_ENV") != "gnu" {
        return;
    }
    let name = if var("CARGO_FEATURE_FULL").is_empty() { "TorrBoost Mini" } else { "TorrBoost" };
    let number = format!("{},{},{},0", var("CARGO_PKG_VERSION_MAJOR"), var("CARGO_PKG_VERSION_MINOR"), var("CARGO_PKG_VERSION_PATCH"));
    let version = env::var("TS_VERSION").unwrap_or_else(|_| format!("{}-dev", var("CARGO_PKG_VERSION")));
    let icon = PathBuf::from(var("CARGO_MANIFEST_DIR")).join("torrserver.ico");
    let icon = icon.display();
    let rc = format!(
        r#"1 ICON "{icon}"
1 VERSIONINFO
FILEVERSION {number}
PRODUCTVERSION {number}
FILEOS 0x40004
FILETYPE 1
BEGIN
  BLOCK "StringFileInfo"
  BEGIN
    BLOCK "040904B0"
    BEGIN
      VALUE "CompanyName", "{name}"
      VALUE "FileDescription", "{name}"
      VALUE "FileVersion", "{version}"
      VALUE "InternalName", "torrserver"
      VALUE "LegalCopyright", "GNU GPL 3.0, see LICENSE"
      VALUE "OriginalFilename", "torrserver.exe"
      VALUE "ProductName", "{name}"
      VALUE "ProductVersion", "{version}"
    END
  END
  BLOCK "VarFileInfo"
  BEGIN
    VALUE "Translation", 0x0409, 0x04B0
  END
END
"#
    );
    let out = PathBuf::from(env::var_os("OUT_DIR").unwrap());
    let (from, to) = (out.join("version.rc"), out.join("version.o"));
    fs::write(&from, rc).unwrap();
    // В Linux имя инструмента с приставкой, в самой Windows — без неё.
    let tools = [format!("{}-w64-mingw32-windres", var("CARGO_CFG_TARGET_ARCH")), "windres".into()];
    let done = tools.iter().any(|t| Command::new(t).arg(&from).arg(&to).status().is_ok_and(|s| s.success()));
    assert!(done, "нет windres из MinGW: в torrserver.exe не будет имени и номера");
    println!("cargo:rustc-link-arg-bins={}", to.display());
}
