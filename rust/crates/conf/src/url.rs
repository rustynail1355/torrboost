//! Адреса прокси и трекеров: ровно столько разбора, сколько нужно, чтобы проверить адрес и
//! спрятать в нём пароль.

pub struct Url<'a> {
    pub scheme: &'a str,
    pub user: Option<&'a str>,
    pub pass: Option<&'a str>,
    /// Адрес с портом.
    pub host: &'a str,
    rest: &'a str,
}

/// Вместо пароля, который не показываем.
pub const HIDDEN: &str = "xxxxx";

impl<'a> Url<'a> {
    pub fn new(s: &'a str) -> Option<Url<'a>> {
        let (scheme, rest) = s.split_once("://")?;
        if s.contains(|c: char| c.is_whitespace() || c.is_control()) || !scheme.chars().all(|c| c.is_ascii_alphanumeric()) {
            return None;
        }
        let (place, rest) = rest.split_at(rest.find(['/', '?', '#']).unwrap_or(rest.len()));
        let (who, host) = place.rsplit_once('@').map_or((None, place), |(w, h)| (Some(w), h));
        let (user, pass) = match who.map(|w| w.split_once(':').map_or((w, None), |(u, p)| (u, Some(p)))) {
            Some((u, p)) => (Some(u), p),
            None => (None, None),
        };
        // Порт — всё после двоеточия, если это не середина адреса IPv6.
        let (name, port) = match host.rsplit_once(':') {
            Some((n, p)) if !p.contains(']') => (n, Some(p)),
            _ => (host, None),
        };
        let v6 = name.starts_with('[') && name.ends_with(']');
        let ok = !name.is_empty() && (v6 || !name.contains([':', '[', ']'])) && port.is_none_or(|p| p.parse::<u16>().is_ok());
        ok.then_some(Url { scheme, user, pass, host, rest })
    }

    pub fn with_password(&self, p: Option<&str>) -> String {
        let who = match (self.user, p) {
            (None, _) => String::new(),
            (Some(u), None) => format!("{u}@"),
            (Some(u), Some(p)) => format!("{u}:{p}@"),
        };
        format!("{}://{who}{}{}", self.scheme, self.host, self.rest)
    }

    /// Чей это пароль: имя и место. Другому серверу он не годится.
    pub fn place(&self) -> String {
        format!("{}@{}", self.user.unwrap_or_default(), self.host)
    }

    /// После адреса ничего нет. Иначе пароль с `/` выглядел бы частью пути, и его увидели бы все.
    pub fn bare(&self) -> bool {
        matches!(self.rest, "" | "/")
    }
}

/// Адрес, который можно показать.
pub fn hide_password(s: &str) -> String {
    match Url::new(s) {
        Some(u) if !u.rest.contains('@') => u.with_password(u.pass.map(|_| HIDDEN)),
        _ if s.is_empty() => String::new(),
        _ => "?".into(),
    }
}

/// Адрес службы без имени с паролем и без параметров: в них бывает ключ.
pub fn hide_inside(s: &str) -> String {
    let (head, tail) = s.split_at(s.find(['?', '#']).unwrap_or(s.len()));
    // Пароль с `/` выглядел бы частью пути, поэтому прячем всё до последней @.
    let (scheme, rest) = head.split_once("://").map_or(("", head), |(a, _)| head.split_at(a.len() + 3));
    let rest = rest.rsplit_once('@').map_or(rest.to_string(), |(_, r)| format!("{HIDDEN}@{r}"));
    format!("{scheme}{rest}{}", if tail.len() > 1 { format!("{}{HIDDEN}", &tail[..1]) } else { String::new() })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn services() {
        for (s, want) in [
            ("http://10.0.0.1:9117/api/v2.0/indexers/all/results/torznab", "http://10.0.0.1:9117/api/v2.0/indexers/all/results/torznab"),
            ("http://me:a/b@h/x?apikey=k&t=a?b", "http://xxxxx@h/x?xxxxx"),
            ("h:9117/x#k", "h:9117/x#xxxxx"),
            ("me:a@h?", "xxxxx@h"),
            ("http://h/x?u=a@b", "http://h/x?xxxxx"),
            ("", ""),
        ] {
            assert_eq!(hide_inside(s), want, "{s}");
        }
    }

    #[test]
    fn addresses() {
        for (s, want) in [
            ("socks5://me:a:@@10.0.0.1:1080", &format!("socks5://me:{}@10.0.0.1:1080", HIDDEN)[..]),
            ("http://me@h/a?b=c", "http://me@h/a?b=c"),
            ("http://[::1]:80/", "http://[::1]:80/"),
            ("http://h:99999", "?"),
            ("http://a:b:c", "?"),
            ("socks5://me:12/ss@h", "?"),
            ("нет", "?"),
            ("", ""),
        ] {
            assert_eq!(hide_password(s), want, "{s}");
        }
    }
}
