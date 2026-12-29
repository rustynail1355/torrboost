//! Модуль `sitefilter`: отказывает страницам сайтов из списка и, если заданы списки, адресам клиентов.
//! Правила, ответы `/waf` и место хранения (раздел `waf` в `settings.json`) — как у TorrServer.

use crate::app::{App, error, json};
use crate::guard::danger;
use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use std::net::IpAddr;
use std::path::Path;
use ts_conf::Config;
use ts_http::{Request, Response};

/// Запрещены всегда, пока модуль включён; тот же список вшит в TorrServer.
const ALWAYS: &[&str] = &[
    "abhq.ru",
    "abmsx.tech",
    "akter.black",
    "bylampa.online",
    "lampa.click",
    "lampa.land",
    "lampa1.ru",
    "line.pm",
    "nnmtv.pw",
    "tvigl.info",
    "uspeh.sbs",
    "usph.xyz",
    "xabb.ru",
];
const STORE: &str = "waf";
/// Предел присланных списков, все вместе: около ста тысяч адресов.
const LISTS_MAX: usize = 2 << 20;
/// О стольких негодных строках рассказываем; остальные пропускаем молча.
const WARNINGS: usize = 100;
/// Имя сайта длиннее не бывает.
const NAME_MAX: usize = 253;

/// Раздел `waf`. Go пишет пустой список и как `null`.
#[derive(Default, Deserialize, Serialize)]
#[serde(default)]
struct Lists {
    version: u32,
    whitelist: Option<Vec<String>>,
    blacklist: Option<Vec<String>>,
    referers: Option<Vec<String>>,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
struct Warning {
    list: &'static str,
    #[serde(skip_serializing_if = "is_zero")]
    line: usize,
    code: &'static str,
}

fn is_zero(n: &usize) -> bool {
    *n == 0
}

/// Списки, готовые к проверке.
pub struct Sites {
    names: HashSet<String>,
    white: Ranges,
    black: Ranges,
    warnings: Vec<Warning>,
    /// Сколько строк пропущено всего.
    bad: usize,
}

impl Sites {
    /// `more` — строка `sites` из раздела модуля.
    pub fn load(conf: &Config, dir: &Path, more: &str) -> Sites {
        let mut warnings = vec![];
        let stored = conf.section(STORE).map(serde_json::from_value).unwrap_or_else(|| Ok(import(conf, dir)));
        let lists = stored.unwrap_or_else(|_| {
            crate::log!("ОШИБКА: запрет сайтов: раздел {STORE} в settings.json не прочитан, списки не действуют");
            warnings.push(Warning { list: "storage", line: 0, code: "read_failed" });
            Lists::default()
        });
        let s = Sites::new(lists, more, warnings);
        if let Some(w) = s.warnings.iter().find(|w| w.line > 0) {
            crate::log!("запрет сайтов: негодных строк пропущено: {}, первая — {}, строка {}", s.bad, w.list, w.line);
        }
        s
    }

    fn new(l: Lists, more: &str, mut warnings: Vec<Warning>) -> Sites {
        let mut bad = 0;
        let mut read = |list: &'static str, code: &'static str, lines: Option<Vec<String>>, take: &mut dyn FnMut(&str) -> bool| {
            for (i, s) in lines.unwrap_or_default().iter().enumerate() {
                let s = s.trim();
                if !s.is_empty() && !s.starts_with('#') && !take(s) {
                    bad += 1;
                    if bad <= WARNINGS {
                        warnings.push(Warning { list, line: i + 1, code });
                    }
                }
            }
        };
        let (mut white, mut black) = (vec![], vec![]);
        read("whitelist", "invalid_ip_range", l.whitelist, &mut |s| range(s).map(|r| white.push(r)).is_some());
        read("blacklist", "invalid_ip_range", l.blacklist, &mut |s| range(s).map(|r| black.push(r)).is_some());
        let mut names: HashSet<String> = ALWAYS.iter().map(|s| s.to_string()).collect();
        read("referers", "invalid_referer", l.referers, &mut |s| rule(s).map(|n| names.insert(n)).is_some());
        for s in more.split(',').map(str::trim).filter(|s| !s.is_empty()) {
            match rule(s) {
                Some(n) => drop(names.insert(n)),
                None => crate::log!("ОШИБКА: [sitefilter] sites: {s:?} не имя сайта, нужно вида example.com"),
            }
        }
        Sites { names, white: Ranges::new(white), black: Ranges::new(black), warnings, bad }
    }

    /// Почему запросу отказано. Сайт проверяется первым: белый список адресов его не пропускает.
    pub fn blocked(&self, r: &Request) -> Option<String> {
        let page = |h| r.header(h).and_then(page_name).filter(|n| self.listed(n));
        // `X-Lampa-Origin` ставит само приложение Lampa на Android: дополнение подменить его не может, а
        // `Referer` и `Origin` может.
        if let Some(name) = page("Referer").or_else(|| page("Origin")).or_else(|| page("X-Lampa-Origin")) {
            return Some(format!("сайт {name}"));
        }
        let ip = r.from.ip();
        self.banned(ip).then(|| format!("адрес {}", ip.to_canonical()))
    }

    pub fn banned(&self, ip: IpAddr) -> bool {
        let ip = ip.to_canonical();
        !self.white.0.is_empty() && !self.white.has(ip) || self.black.has(ip)
    }

    /// Сам сайт или любой его поддомен.
    fn listed(&self, name: &str) -> bool {
        let mut rest = Some(name);
        while let Some(n) = rest {
            if self.names.contains(n) {
                return true;
            }
            rest = n.split_once('.').map(|(_, n)| n);
        }
        false
    }
}

/// Промежутки адресов: по порядку и без пересечений, поэтому длина списка на проверку почти не влияет.
/// IPv4 и IPv6 не смешиваются: в порядке `IpAddr` любой IPv4 меньше любого IPv6.
struct Ranges(Vec<(IpAddr, IpAddr)>);

impl Ranges {
    fn new(mut all: Vec<(IpAddr, IpAddr)>) -> Ranges {
        all.sort_unstable();
        all.dedup_by(|b, a| {
            let joins = b.0 <= a.1;
            if joins {
                a.1 = a.1.max(b.1);
            }
            joins
        });
        all.shrink_to_fit();
        Ranges(all)
    }

    fn has(&self, ip: IpAddr) -> bool {
        let n = self.0.partition_point(|r| r.0 <= ip);
        n > 0 && ip <= self.0[n - 1].1
    }
}

/// Строка списка: адрес, `первый-последний`, подсеть; перед ними может стоять `название:`.
fn range(s: &str) -> Option<(IpAddr, IpAddr)> {
    span(s).or_else(|| s.split_once(':').filter(|(name, _)| !name.trim().is_empty()).and_then(|(_, s)| span(s)))
}

fn span(s: &str) -> Option<(IpAddr, IpAddr)> {
    let ip = |s: &str| s.trim().parse::<IpAddr>().ok();
    let (a, b) = if let Some((a, bits)) = s.trim().split_once('/') {
        let bits: u32 = bits.parse().ok().filter(|_| bits.bytes().all(|c| c.is_ascii_digit()))?;
        match ip(a)? {
            IpAddr::V4(a) if bits <= 32 => {
                let rest = u32::MAX.checked_shr(bits).unwrap_or(0);
                (IpAddr::V4((u32::from(a) & !rest).into()), IpAddr::V4((u32::from(a) | rest).into()))
            }
            IpAddr::V6(a) if bits <= 128 => {
                let rest = u128::MAX.checked_shr(bits).unwrap_or(0);
                (IpAddr::V6((u128::from(a) & !rest).into()), IpAddr::V6((u128::from(a) | rest).into()))
            }
            _ => return None,
        }
    } else if let Some((a, b)) = s.split_once('-') {
        (ip(a)?, ip(b)?)
    } else {
        (ip(s)?, ip(s)?)
    };
    let (a, b) = (a.to_canonical(), b.to_canonical());
    (a.is_ipv4() == b.is_ipv4() && a <= b).then_some((a, b))
}

/// Сайт из списка: `example.com`, `http://example.com/`, `пример.рф`. Поддомены входят сами, `*` не нужна.
fn rule(s: &str) -> Option<String> {
    let at = match s.split_once("://") {
        Some((scheme, rest)) if ["http", "https"].iter().any(|s| s.eq_ignore_ascii_case(scheme)) => rest.strip_suffix('/').unwrap_or(rest),
        Some(_) => return None,
        None => s,
    };
    if at.contains(['/', '?', '#', '@', '*']) {
        return None;
    }
    let name = tidy(host(at))?;
    let word = |l: &str| !l.is_empty() && l.len() <= 63 && !l.starts_with('-') && !l.ends_with('-');
    let fits = |l: &str| word(l) && l.chars().all(|c| c.is_alphanumeric() || c == '-');
    (name.parse::<IpAddr>().is_ok() || name.split('.').all(fits)).then_some(name)
}

/// Имя сайта из `Referer` или `Origin`.
fn page_name(v: &str) -> Option<String> {
    let at = v.trim().split_once("://")?.1.split(['/', '?', '#']).next()?;
    tidy(host(at.rsplit('@').next()?))
}

/// Имя без порта и скобок.
fn host(at: &str) -> &str {
    match at.strip_prefix('[') {
        Some(v6) => v6.split(']').next().unwrap_or(v6),
        None if at.matches(':').count() == 1 => at.split(':').next().unwrap_or(at),
        None => at,
    }
}

/// Одно имя — одна запись: маленькими буквами, без точки в конце, русское — как его шлёт браузер.
fn tidy(name: &str) -> Option<String> {
    let name = name.trim().trim_end_matches('.');
    if name.is_empty() || name.len() > NAME_MAX {
        return None;
    }
    let name = name.to_lowercase();
    if let Ok(ip) = name.parse::<IpAddr>() {
        return Some(ip.to_canonical().to_string());
    }
    let part = |l: &str| if l.is_ascii() { l.to_string() } else { format!("xn--{}", punycode(l)) };
    Some(name.split('.').map(part).collect::<Vec<_>>().join("."))
}

/// RFC 3492. Длину имени ограничивает `tidy`, поэтому числа не переполняются.
fn punycode(s: &str) -> String {
    let all: Vec<u64> = s.chars().map(|c| c as u64).collect();
    let mut out: String = s.chars().filter(char::is_ascii).collect();
    let plain = out.len() as u64;
    if plain > 0 {
        out.push('-');
    }
    let (mut n, mut delta, mut bias, mut done) = (128, 0, 72, plain);
    while done < all.len() as u64 {
        let next = all.iter().copied().filter(|c| *c >= n).min().unwrap_or(n);
        delta += (next - n) * (done + 1);
        n = next;
        for &c in &all {
            delta += u64::from(c < n);
            if c != n {
                continue;
            }
            let (mut q, mut k) = (delta, 36);
            loop {
                let t = if k <= bias { 1 } else { (k - bias).min(26) };
                let digit = if q < t { q } else { t + (q - t) % (36 - t) };
                out.push(if digit < 26 { b'a' + digit as u8 } else { b'0' + (digit - 26) as u8 } as char);
                if q < t {
                    break;
                }
                q = (q - t) / (36 - t);
                k += 36;
            }
            delta /= if done == plain { 700 } else { 2 };
            delta += delta / (done + 1);
            let mut k = 0;
            while delta > 455 {
                delta /= 35;
                k += 36;
            }
            bias = k + 36 * delta / (delta + 38);
            delta = 0;
            done += 1;
        }
        delta += 1;
        n += 1;
    }
    out
}

fn lines(text: &str) -> Option<Vec<String>> {
    Some(text.replace("\r\n", "\n").split('\n').filter(|l| !l.trim().is_empty()).map(String::from).collect())
}

fn save(conf: &Config, l: &Lists) -> Result<(), String> {
    conf.set_section(STORE, serde_json::to_value(l).map_err(|e| e.to_string())?)
}

/// Списки из `wip.txt` и `bip.txt` старых версий. Переносит их в `settings.json`, как TorrServer; если
/// нельзя (только чтение, файл не читается), они действуют прямо отсюда до следующего запуска.
fn import(conf: &Config, dir: &Path) -> Lists {
    let (mut l, mut found, mut whole) = (Lists { version: 1, referers: Some(vec![]), ..Lists::default() }, vec![], true);
    for (name, to) in [("wip.txt", &mut l.whitelist), ("bip.txt", &mut l.blacklist)] {
        let path = dir.join(name);
        *to = Some(vec![]);
        match std::fs::read(&path) {
            Ok(b) => {
                *to = lines(String::from_utf8_lossy(&b).trim_start_matches('\u{feff}'));
                found.push(path);
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => {
                crate::log!("ОШИБКА: запрет сайтов: {name} не прочитан: {e}");
                whole = false;
            }
        }
    }
    if found.is_empty() || !whole || conf.read_only() {
        return l;
    }
    if let Err(e) = save(conf, &l) {
        crate::log!("запрет сайтов: wip.txt и bip.txt не перенесены: {e}");
        return l;
    }
    for p in found {
        if let Err(e) = std::fs::rename(&p, p.with_extension("txt.bak")) {
            crate::log!("запрет сайтов: {}: {e}", p.display());
        }
    }
    crate::log!("запрет сайтов: списки wip.txt и bip.txt перенесены в settings.json");
    l
}

#[derive(Serialize)]
struct Answer<'a> {
    whitelist: String,
    blacklist: String,
    referers: String,
    ip_enabled: bool,
    referer_enabled: bool,
    read_only: bool,
    warnings: &'a [Warning],
}

/// `/waf`: GET показывает списки, POST заменяет все три сразу. Чужому сайту закрыто и чтение: в
/// списках адреса домашних устройств.
pub fn waf(app: &App, r: &mut Request) -> Result<Response, Response> {
    danger(r)?;
    if r.method == "POST" {
        if app.conf.read_only() {
            return Err(error(403, "Read-only mode"));
        }
        let b = r.body(LISTS_MAX)?;
        #[derive(Deserialize)]
        struct Sent {
            whitelist: String,
            blacklist: String,
            referers: String,
        }
        let s: Sent = serde_json::from_slice(&b).map_err(|e| error(400, &e.to_string()))?;
        let l = Lists { version: 1, whitelist: lines(&s.whitelist), blacklist: lines(&s.blacklist), referers: lines(&s.referers) };
        app.changed(|| {
            save(&app.conf, &l).map_err(|e| error(500, &e))?;
            app.gate().reload_sites(&app.conf, &app.dir);
            Ok(())
        })?;
    }
    let Some(now) = app.gate().sites() else { return Err(Response::new(404)) };
    let l: Lists = app.conf.section(STORE).and_then(|v| serde_json::from_value(v).ok()).unwrap_or_default();
    let text = |l: Option<Vec<String>>| l.unwrap_or_default().join("\n");
    Ok(json(&Answer {
        whitelist: text(l.whitelist),
        blacklist: text(l.blacklist),
        referers: text(l.referers),
        ip_enabled: !now.white.0.is_empty() || !now.black.0.is_empty(),
        referer_enabled: !now.names.is_empty(),
        read_only: app.conf.read_only(),
        warnings: &now.warnings,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sites(white: &str, black: &str, names: &str) -> Sites {
        Sites::new(Lists { version: 1, whitelist: lines(white), blacklist: lines(black), referers: lines(names) }, "", vec![])
    }

    #[test]
    fn addresses() {
        let s = sites("", "10.0.0.5-10.0.0.9\nдом: 10.0.0.8/30\n# нет\n\n::ffff:1.2.3.0/120\nfd00::/8\nlan:fe80::1\n8.8.8.8", "");
        assert!(s.warnings.is_empty(), "{:?}", s.warnings);
        assert_eq!(s.black.0.len(), 5, "пересечения слиты");
        for (ip, bad) in [
            ("10.0.0.4", false),
            ("10.0.0.5", true),
            ("10.0.0.11", true),
            ("10.0.0.12", false),
            ("::ffff:10.0.0.7", true),
            ("1.2.3.255", true),
            ("1.2.4.0", false),
            ("fd12::1", true),
            ("fe80::1", true),
            ("fe80::2", false),
            ("::1", false),
        ] {
            assert_eq!(s.banned(ip.parse().unwrap()), bad, "{ip}");
        }
        let s = sites("0.0.0.0/0", "192.168.0.7/32", "");
        for (ip, bad) in [("1.1.1.1", false), ("255.255.255.255", false), ("192.168.0.7", true), ("::1", true)] {
            assert_eq!(s.banned(ip.parse().unwrap()), bad, "{ip}");
        }
        for bad in ["x", "1.2.3.4/33", "1.2.3.4/+8", "1.2.3.4/", "9.9.9.9-1.1.1.1", "1.1.1.1-::1", ":1.1.1.1", "a:", "::ffff:0:0/90"] {
            assert_eq!(sites(bad, "", "").warnings, [Warning { list: "whitelist", line: 1, code: "invalid_ip_range" }], "{bad}");
        }
        assert!(!sites("мусор", "", "").banned("1.1.1.1".parse().unwrap()), "негодный белый список никого не запирает, как у TorrServer");
    }

    #[test]
    fn names() {
        let s = sites("", "", "Bad.Example.\nhttp://two.example:80/\nпример.рф\nbücher.example\n10.0.0.1\n[fd00::1]:80");
        assert!(s.warnings.is_empty(), "{:?}", s.warnings);
        for (from, bad) in [
            ("http://bad.example", true),
            ("https://a.b.BAD.example.:8443/x?y#z", true),
            ("http://user:p@bad.example/", true),
            ("http://notbad.example/", false),
            ("http://bad.example.org/", false),
            ("http://good.org/?http://bad.example/", false),
            ("http://good.org\u{0}", false),
            ("http://two.example", true),
            ("http://xn--e1afmkfd.xn--p1ai/", true),
            ("http://пример.рф/", true),
            ("http://xn--bcher-kva.example", true),
            ("http://10.0.0.1:8090", true),
            ("http://[fd00:0::1]/", true),
            ("https://x.bylampa.online/", true),
            ("null", false),
            ("", false),
        ] {
            assert_eq!(page_name(from).is_some_and(|n| s.listed(&n)), bad, "{from}");
        }
        for bad in ["*.x.org", "ftp://x.org", "x.org/a", "a@x.org", "-x.org", "x..org", "x y.org", "http://x.org/?a"] {
            assert_eq!(sites("", "", bad).warnings, [Warning { list: "referers", line: 1, code: "invalid_referer" }], "{bad}");
        }
        assert_eq!(page_name(&format!("http://{}", "щ".repeat(20000))), None);
        let s = sites("", &"x\n".repeat(5000), "");
        assert_eq!((s.warnings.len(), s.bad), (WARNINGS, 5000));
    }
}
