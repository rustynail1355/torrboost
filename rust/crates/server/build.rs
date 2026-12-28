//! Сведения о программе для Windows: имя, номер и лицензия во вкладке «Подробно» свойств `torrserver.exe`.
//! Без них SignPath файл не подпишет, а Windows и антивирусы видят безымянную программу.
use std::{env, fs, path::PathBuf, process::Command};

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-env-changed=TS_VERSION");
    let var = |k: &str| env::var(k).unwrap_or_default();
    if var("CARGO_CFG_TARGET_OS") != "windows" || var("CARGO_CFG_TARGET_ENV") != "gnu" {
        return;
    }
    let name = if var("CARGO_FEATURE_FULL").is_empty() { "TorrServer Boost Mini" } else { "TorrServer Boost" };
    let number = format!("{},{},{},0", var("CARGO_PKG_VERSION_MAJOR"), var("CARGO_PKG_VERSION_MINOR"), var("CARGO_PKG_VERSION_PATCH"));
    let version = env::var("TS_VERSION").unwrap_or_else(|_| format!("{}-dev", var("CARGO_PKG_VERSION")));
    let rc = format!(
        r#"1 VERSIONINFO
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
