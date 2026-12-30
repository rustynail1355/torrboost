//! Граница между качалкой и остальным сервером.
//!
//! Качалка реализует [`Engine`] и не знает про HTTP, файлы настроек и приложения. Сервер
//! знает только этот файл, поэтому обе стороны пишутся отдельно. Меняется он по договорённости
//! обеих сторон: каждое поле здесь кому-то нужно, лишних не держим.

use std::fmt;
use std::fs::File;
use std::net::{IpAddr, SocketAddr};
use std::path::PathBuf;
use std::str::FromStr;
use std::sync::Arc;
use std::time::Duration;

/// Заголовок, который качалка ставит в каждый свой запрос HTTP: к трекеру, за .torrent, после
/// перенаправления. Сервер отказывает запросам с ним: иначе чужая раздача управляла бы им его же руками.
pub const OWN_HEADER: &str = "X-TorrServer-Own";

/// Хеш раздачи.
#[derive(Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct Hash(pub [u8; 20]);

impl fmt::Display for Hash {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        self.0.iter().try_for_each(|b| write!(f, "{b:02x}"))
    }
}

impl fmt::Debug for Hash {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        write!(f, "{self}")
    }
}

impl FromStr for Hash {
    type Err = Error;
    fn from_str(s: &str) -> Result<Hash> {
        let b = s.as_bytes();
        let digit = |c: u8| (c as char).to_digit(16).ok_or(Error::BadLink);
        if b.len() != 40 {
            return Err(Error::BadLink);
        }
        let mut h = [0; 20];
        for (i, x) in h.iter_mut().enumerate() {
            *x = (digit(b[2 * i])? << 4 | digit(b[2 * i + 1])?) as u8;
        }
        Ok(Hash(h))
    }
}

/// Что известно о раздаче до того, как качалка её открыла: из magnet, .torrent или базы.
#[derive(Clone, Debug)]
pub struct Source {
    pub hash: Hash,
    pub name: String,
    pub trackers: Vec<String>,
    pub peers: Vec<SocketAddr>,
    /// Словарь `info` как есть. Пусто — качалка узнает его у пиров.
    pub info: Vec<u8>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct FileInfo {
    /// Вместе с именем раздачи, через `/`. Имена приходят от чужих людей: как путь на диске не использовать.
    pub path: String,
    pub len: u64,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Phase {
    /// Описания ещё нет: файлы и размер неизвестны.
    GettingInfo,
    Working,
    Closed,
}

/// Раздача в этот момент. `files` — в том порядке, в котором их нумеруют приложения (с единицы).
#[derive(Clone, Debug)]
pub struct Torrent {
    pub hash: Hash,
    pub name: String,
    pub phase: Phase,
    pub size: u64,
    pub piece_len: u64,
    pub files: Arc<[FileInfo]>,
    pub trackers: Arc<[String]>,
    pub stats: Stats,
}

/// Счётчики с открытия раздачи; скорости — байт в секунду, их считает качалка.
#[derive(Clone, Copy, Debug, Default)]
pub struct Stats {
    /// Проверенные данные, которые сейчас лежат в кэше.
    pub loaded: u64,
    pub down_speed: f64,
    pub up_speed: f64,
    pub peers_known: u32,
    pub peers_pending: u32,
    pub peers_active: u32,
    pub peers_dialing: u32,
    pub peers_utp: u32,
    pub seeders: u32,
    /// Всё, что прошло по сети, вместе со служебным.
    pub read: u64,
    pub read_data: u64,
    pub read_useful: u64,
    pub written: u64,
    pub written_data: u64,
    pub blocks_read: u64,
    pub blocks_useful: u64,
    pub blocks_wasted: u64,
    pub blocks_written: u64,
    pub pieces_good: u64,
    pub pieces_bad: u64,
    /// Предзагрузка: сколько просили и сколько уже есть.
    pub preload_size: u64,
    pub preloaded: u64,
    /// Откуда узнали о пирах, по порядку `Origin::ALL`.
    pub origins: [Origins; 6],
}

/// Кто первым назвал адрес пира. Тот же адрес потом могли назвать и другие.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Origin {
    /// Из ссылки, файла .torrent или от приложения.
    #[default]
    Link,
    Tracker,
    Dht,
    /// Другой пир.
    Pex,
    /// Сосед по домашней сети.
    Lpd,
    /// Позвонил сам.
    Incoming,
}

impl Origin {
    pub const ALL: [Origin; 6] = [Origin::Link, Origin::Tracker, Origin::Dht, Origin::Pex, Origin::Lpd, Origin::Incoming];

    pub fn name(self) -> &'static str {
        match self {
            Origin::Link => "link",
            Origin::Tracker => "tracker",
            Origin::Dht => "dht",
            Origin::Pex => "pex",
            Origin::Lpd => "lpd",
            Origin::Incoming => "incoming",
        }
    }
}

/// Пиры из одного источника.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Origins {
    /// Сколько адресов помним сейчас.
    pub known: u32,
    /// Сколько поздоровались с нами с начала раздачи: это и есть живые. Повторы не в счёт, соседи за одним IP,
    /// которые звонят сами, сходят за одного.
    pub met: u32,
    /// Сколько подключено сейчас.
    pub active: u32,
}

/// Один подключённый пир, для веб-страницы и разбора пауз.
#[derive(Clone, Debug)]
pub struct Peer {
    pub addr: SocketAddr,
    pub client: String,
    pub utp: bool,
    pub encrypted: bool,
    pub down_speed: f64,
    pub up_speed: f64,
    pub useful: u64,
    /// Доля раздачи, которая у него есть: 0…1.
    pub has: f32,
    /// Он не разрешает качать.
    pub choked: bool,
    pub origin: Origin,
}

/// Трекер раздачи, для веб-страницы.
#[derive(Clone, Debug, PartialEq)]
pub struct Tracker {
    /// Только имя и порт: в полном адресе бывает личный ключ.
    pub host: String,
    /// Ответил ли в последний раз; `None` — ещё ждём.
    pub ok: Option<bool>,
    /// Через сколько спросим снова.
    pub next: Option<Duration>,
}

/// Кэш одной раздачи. Кусков, которых в кэше нет, в списке нет.
#[derive(Clone, Debug, Default)]
pub struct Cache {
    pub capacity: u64,
    pub filled: u64,
    pub piece_len: u64,
    pub pieces: u32,
    pub list: Vec<Piece>,
    pub readers: Vec<Window>,
}

#[derive(Clone, Copy, Debug)]
pub struct Piece {
    pub id: u32,
    pub len: u64,
    /// Сколько байт записано. Полный размер ещё не значит «проверен».
    pub have: u64,
    /// Сумма сошлась.
    pub verified: bool,
    pub priority: u8,
}

/// Что держит вокруг себя один читатель: номера кусков.
#[derive(Clone, Copy, Debug)]
pub struct Window {
    pub first: u32,
    pub at: u32,
    pub last: u32,
}

/// Что и куда скачать обычными файлами.
#[derive(Clone, Debug, PartialEq)]
pub struct Keep {
    /// В том порядке, в каком качать.
    pub files: Vec<KeepFile>,
    /// От этих файлов отказались: они ещё лежат на диске, и куски на границе с ними надо сначала сберечь.
    pub gone: Vec<KeepFile>,
    /// Начатый файл носит имя с `.part`, а не сразу своё.
    pub part: bool,
    /// Папка, внутри которой всё это лежит. Её нет — диск не подключён, сами не создаём.
    pub root: PathBuf,
    /// Папка кусков, которые заходят в невыбранный файл: без чужой части кусок не проверить и не раздать.
    pub edges: PathBuf,
    /// Файл, где записано, какие куски уже проверены.
    pub map: PathBuf,
}

#[derive(Clone, Debug, PartialEq)]
pub struct KeepFile {
    /// Номер с единицы, как в `Torrent::files`.
    pub file: usize,
    /// Имя готового файла.
    pub path: PathBuf,
}

/// Почему скачивание стоит.
#[derive(Clone, Debug, PartialEq)]
pub enum KeepTrouble {
    /// Кончилось место на диске.
    Full,
    /// Скачанного нет на месте: файл унесли или диск не подключён.
    Missing(PathBuf),
    Io(String),
}

impl fmt::Display for KeepTrouble {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        match self {
            KeepTrouble::Full => f.write_str("на диске кончилось место"),
            KeepTrouble::Missing(p) => write!(f, "нет на месте: {}", p.display()),
            KeepTrouble::Io(e) => f.write_str(e),
        }
    }
}

/// Что делать с раздачей, которую качают в файлы, кроме просмотра.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub enum Load {
    #[default]
    Off,
    /// Качать, пока это не мешает просмотру.
    Download,
    /// Отдавать всем, кто просит, пока никто не смотрит.
    Seed,
}

/// Как идёт скачивание в файлы.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Kept {
    /// Номера файлов в том порядке, в каком их просили.
    pub ids: Vec<usize>,
    /// Сколько байт каждого из них уже есть и готов ли он.
    pub files: Vec<(u64, bool)>,
    /// Просмотр качать не мешает: нет данных — значит, их нет у пиров.
    pub calm: bool,
    /// Что лежит на диске, уже известно; до этого числа неполные.
    pub ready: bool,
    pub trouble: Option<KeepTrouble>,
    /// Осталось перечитать байт: идёт полная проверка.
    pub checking: u64,
    /// Сколько полных проверок уже закончилось.
    pub checked: u32,
    /// Номер просьбы: у новой счёт проверок свой.
    pub turn: u64,
}

/// Кусок файла раздачи, готовый к отправке.
pub enum Chunk {
    /// Лежит на диске. Файл открыт, поэтому вытеснение из кэша отправке не мешает. Кусок,
    /// который не сошёлся или вытеснен, качается заново в новый файл: этот, возможно, ещё отправляют.
    File { file: Arc<File>, at: u64, len: usize },
    /// Лежит в памяти (кэш в памяти): часть куска, без копирования.
    Memory { data: Arc<[u8]>, at: usize, len: usize },
}

/// Как читать.
#[derive(Clone, Copy, Debug)]
pub struct ReadOptions {
    /// Отдавать блок сразу после записи, не дожидаясь проверки всего куска. Старт и перемотка
    /// быстрее, но испорченный блок может дойти до плеера. В настройках — `ResponsiveMode`.
    pub unverified: bool,
}

/// Один читатель одного файла. Закрывается, когда его уронили: ожидание снимается, окно
/// кэша освобождается.
pub trait Reader: Send {
    fn size(&self) -> u64;

    /// Данные с места `at` файла, не больше `max` и не меньше одного байта. `None` — за `wait`
    /// ничего не пришло: можно спросить снова, и это не ошибка. Прыжок `at` — перемотка. Место
    /// за концом файла — `Error::NoFile`. Один ответ не длиннее куска раздачи.
    fn next(&mut self, at: u64, max: usize, wait: Duration) -> Result<Option<Chunk>>;
}

/// Качалка. Все методы, кроме `next` у читателя, отвечают сразу и сети не ждут.
pub trait Engine: Send + Sync {
    /// Открывает раздачу. Уже открытую не перезапускает, но берёт из `src` то, чего у неё нет:
    /// трекеры, пиров и описание. Простаивающие раздачи закрывает сервер, а не качалка.
    fn add(&self, src: Source) -> Result<()>;
    fn get(&self, hash: Hash) -> Option<Torrent>;
    fn list(&self) -> Vec<Torrent>;
    /// Ждёт описания раздачи. `None` — не дождались или раздачу закрыли.
    fn wait_info(&self, hash: Hash, wait: Duration) -> Option<Torrent>;
    /// Словарь `info`: его сохраняют в базу, чтобы в следующий раз не спрашивать у пиров.
    fn info(&self, hash: Hash) -> Option<Arc<[u8]>>;
    /// Закрывает раздачу и её читателей: их `next` вернёт `Error::Closed`. После возврата `get` её
    /// не видит, а `add` открывает заново. `erase` — вместе с кэшем на диске: он исчезнет чуть позже.
    fn close(&self, hash: Hash, erase: bool) -> Result<()>;

    /// `file` — номер с единицы, как в `Torrent::files`. До описания раздачи — `Error::NoFile`.
    /// Читателей может быть несколько; когда их окна больше кэша, каждому достаётся поровну, а
    /// место, которого плеер ждёт прямо сейчас, не вытесняется никогда.
    fn open(&self, hash: Hash, file: usize, how: ReadOptions) -> Result<Box<dyn Reader>>;
    /// Начинает предзагрузку начала и конца файла; ход виден в `Stats`. Новая заменяет прежнюю,
    /// `size` 0 — отменяет. Когда она закончена или отменена, `preload_size` снова 0.
    fn preload(&self, hash: Hash, file: usize, size: u64) -> Result<()>;

    /// Скачивать раздачу в обычные файлы. Скачанное играет и раздаётся прямо из них, в кэше места не занимает. Повтор той же
    /// просьбы после беды проверяет её заново. Выбор файлов может меняться, но те, от которых отказались, надо назвать в
    /// `gone`; стирает их тот, кто просил, когда новая просьба готова. Само скачивание включает `load`. Действует, пока
    /// раздача открыта.
    fn keep(&self, _hash: Hash, _what: &Keep) -> Result<()> {
        Err(Error::Unsupported("скачивание не поддерживается"))
    }
    fn load(&self, _hash: Hash, _how: Load) -> Result<()> {
        Err(Error::Unsupported("скачивание не поддерживается"))
    }
    /// `None` — раздача закрыта или скачивать её не просили.
    fn kept(&self, _hash: Hash) -> Option<Kept> {
        None
    }
    /// Перечитать всё скачанное; испорченное скачается заново.
    fn recheck(&self, _hash: Hash) -> Result<()> {
        Err(Error::Unsupported("скачивание не поддерживается"))
    }

    /// Проверка скорости с пирами: снимает ограничения приёма для одной раздачи и качает её без
    /// плеера, пока не выйдет время или объём. `max` 0 — прервать. Вторая сразу — ошибка. Потом ограничения возвращаются сами; ход виден в `Stats`.
    fn speed_test(&self, hash: Hash, time: Duration, max: u64) -> Result<()>;

    /// Порт, на котором ждём пиров.
    fn port(&self) -> u16;
    /// Как у нас дела с сетью. Спрашивает роутер заново, поэтому, в отличие от остальных, отвечает до 15 секунд.
    fn health(&self) -> Option<Health> {
        None
    }
    fn peers(&self, hash: Hash) -> Option<Vec<Peer>>;
    /// Трекеры раздачи и как они отвечают.
    fn trackers(&self, _hash: Hash) -> Option<Vec<Tracker>> {
        None
    }
    fn cache(&self, hash: Hash) -> Option<Cache>;

    /// Новые настройки на ходу. `false` — часть из них подействует только после перезапуска качалки.
    fn configure(&self, set: &Settings) -> Result<bool>;
    /// Закрывает всё и записывает то, что нужно записать. После возврата нет ни потоков, ни портов.
    fn stop(&self);
}

/// Чем закончилась просьба к роутеру открыть порт.
#[derive(Clone, Debug, Default, PartialEq)]
pub enum Router {
    /// Не просим: выключено в настройках, пиры идут через прокси или порт открыт только этой машине.
    #[default]
    Off,
    /// Ещё не ответил.
    Asking,
    /// Не нашёлся.
    Silent,
    /// Не нужен: адрес из интернета у самой машины.
    Direct,
    /// Не открыл хотя бы один протокол; дальше — почему.
    Refused(String),
    /// Открыл: каким способом и под каким адресом виден он сам, если сказал.
    Open { by: &'static str, wan: Option<IpAddr> },
}

/// Связь качалки с миром, для кнопки «Проверить». Здесь только то, что видно изнутри; выводы делает сервер.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Health {
    /// Порт для пиров на этой машине.
    pub port: u16,
    /// Он же снаружи: роутер мог дать другой.
    pub outer: u16,
    pub router: Router,
    /// Сколько подключений TCP пришло с адресов IPv4 интернета и сколько секунд назад было последнее. Это и есть
    /// доказательство, что порт открыт. Роутер закрыл порт — счёт начинается заново.
    pub incoming: u64,
    pub quiet: u64,
    pub dht: bool,
    /// Сколько узлов DHT ответили в последнем законченном поиске; `None` — такого ещё не было.
    pub nodes: Option<usize>,
    pub searching: bool,
    /// Трекеры открытых раздач: ответили, не ответили, ещё ждём.
    pub trackers: [usize; 3],
    /// Папка кэша, какой её взяла качалка; `None` — кэш в памяти.
    pub cache_dir: Option<std::path::PathBuf>,
    pub cache_size: u64,
    /// Сколько байт кэша лежит на диске.
    pub cached: u64,
}

/// Настройки качалки. Разбор `torrserver.conf` и `settings.json` — дело сервера.
#[derive(Clone, Debug, PartialEq)]
pub struct Settings {
    /// Папка кэша; `None` — кэш в памяти.
    pub cache_dir: Option<std::path::PathBuf>,
    /// На все раздачи вместе, и на закрытые, что ещё лежат на диске. В TorrServer — на каждую отдельно.
    pub cache_size: u64,
    /// Доля кэша впереди плеера, проценты.
    pub read_ahead: u8,
    /// Сколько байт следующей серии скачать заранее, когда у текущей есть запас; 0 — не скачивать.
    pub next_episode: u64,
    /// Удалять кэш на диске, когда раздача закрывается.
    pub clear_on_stop: bool,
    /// Файл памяти о хороших и плохих пирах.
    pub peers_file: Option<std::path::PathBuf>,
    /// Файл со списком запрещённых адресов; его может и не быть.
    pub blocklist: Option<std::path::PathBuf>,
    /// Порт для пиров; 0 — любой свободный.
    pub port: u16,
    /// Адрес и порт для пиров, если сетей несколько: важнее `port`.
    pub listen: Option<SocketAddr>,
    /// Порт нашего HTTP. На него на адресах этой машины качалка не ходит ни по трекерам, ни по
    /// перенаправлениям: иначе чужая раздача управляла бы сервером.
    pub own_port: u16,
    pub connections: usize,
    /// Байт в секунду, 0 — без ограничения.
    pub down_limit: u64,
    pub up_limit: u64,
    /// Предел только для скачивания в файлы; просмотра он не касается.
    pub load_limit: u64,
    /// `None` — качать на полной скорости. `down_limit` действует и с правилами.
    pub pace: Option<Pace>,
    pub upload: bool,
    pub tcp: bool,
    pub utp: bool,
    /// Приёмный буфер uTP, байты.
    pub utp_buffer: usize,
    pub dht: bool,
    pub pex: bool,
    pub lpd: bool,
    pub lpd_ipv6: bool,
    pub ipv6: bool,
    pub upnp: bool,
    /// Только шифрованные подключения.
    pub encrypt: bool,
    /// Пиру, который позвонил сам и умеет и с шифром, и без, отвечать с шифром.
    pub encrypt_incoming: bool,
    /// Самим звонить сначала без шифра, а с шифром — тем, кто так не принял.
    pub plain_first: bool,
    pub trackers: Trackers,
    pub default_trackers: Vec<String>,
    pub trackers_list: TrackersList,
    pub trackers_refresh: Duration,
    pub proxy: Option<Proxy>,
    pub public_ipv4: PublicIp,
    pub public_ipv6: PublicIp,
    pub dns: Dns,
    pub tuning: Tuning,
}

/// `RetrackersMode`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Trackers {
    /// Только из раздачи.
    Own,
    /// Из раздачи и список по умолчанию.
    Add,
    /// Никаких.
    Remove,
    /// Только список по умолчанию.
    Replace,
}

/// Правила скорости по запасу впереди плеера, раздел `[speed]`.
#[derive(Clone, Debug, PartialEq)]
pub struct Pace {
    /// По возрастанию порога; у последнего порог `Always`.
    pub rules: Vec<PaceRule>,
    /// На каком отрезке запаса плавно переходить от одной скорости к другой.
    pub smooth: Duration,
    pub slow_down: Duration,
    pub speed_up: Duration,
    /// Сколько ждать плеер, который закрыл соединение, прежде чем считать, что он ушёл.
    pub player_gap: Duration,
}

/// Пока запас меньше порога, качать с такой скоростью.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PaceRule {
    pub until: Until,
    pub speed: PaceSpeed,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Until {
    /// Время просмотра.
    Time(Duration),
    /// Байты.
    Size(u64),
    Always,
}

/// Байт в секунду: `fixed + bitrates * битрейт фильма`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PaceSpeed {
    pub fixed: f64,
    pub bitrates: f64,
}

impl PaceSpeed {
    /// `None` — правилу нужен битрейт, а он ещё неизвестен.
    pub fn at(&self, bitrate: Option<f64>) -> Option<f64> {
        if self.bitrates == 0. { Some(self.fixed) } else { Some(self.fixed + self.bitrates * bitrate?) }
    }
}

#[derive(Clone, PartialEq)]
pub struct Proxy {
    /// `socks5://user:pwd@host:port`; ещё бывает socks5h, socks4, socks4a, http, https.
    pub url: String,
    pub mode: ProxyMode,
}

/// Адрес не показываем: в нём бывает пароль, а отладочный вывод попадает в журнал.
impl fmt::Debug for Proxy {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        write!(f, "Proxy({:?})", self.mode)
    }
}

/// Что пускать через прокси.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum ProxyMode {
    Trackers,
    Peers,
    All,
}

/// Откуда брать общие трекеры, кроме `default_trackers`.
#[derive(Clone, Debug, PartialEq)]
pub enum TrackersList {
    /// Готовый список из интернета.
    Auto,
    No,
    Url(String),
}

/// Внешний адрес, который называем трекерам и пирам.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum PublicIp {
    /// Спросить у сервиса в интернете.
    Ask,
    No,
    Is(IpAddr),
}

/// Чем узнавать адреса по именам.
#[derive(Clone, Debug, PartialEq)]
pub enum Dns {
    /// Системой, а если не отвечает — запасными серверами.
    Auto,
    System,
    Own(Vec<SocketAddr>),
}

/// Разделы `[urgent]`, `[known_peers]` и `[expert]`: подобранные числа, их почти никто не меняет.
/// Имена — как в файле настроек.
#[derive(Clone, Debug, PartialEq)]
pub struct Tuning {
    pub urgent_delay: Duration,
    pub urgent_window: Duration,
    pub urgent_copies: u32,
    /// Байт в секунду.
    pub good_speed: u64,
    pub good_queue: u32,
    pub dead_after: u32,
    pub keep: Duration,
    pub keep_max: Duration,
    pub dropped: Duration,
    pub known_size: usize,
    pub connect_timeout: Duration,
    pub handshake_timeout: Duration,
    pub half_open: usize,
    pub reserve: usize,
    pub repeat_after: Duration,
    pub start_queue: u32,
    pub trials: usize,
    /// 0…1.
    pub top_share: f64,
    pub top_min: usize,
    pub silent_after: Duration,
    pub choked_after: Duration,
    pub prove_time: Duration,
    pub replace_every: Duration,
    pub ban_after: u32,
    /// Начало и конец файла этого размера из кэша не вытеснять.
    pub keep_ends: u64,
    /// Писать в журнал причину, если плеер ждёт данные дольше.
    pub stall_after: Duration,
}

impl Default for Tuning {
    fn default() -> Tuning {
        let ms = Duration::from_millis;
        let s = Duration::from_secs;
        Tuning {
            urgent_delay: ms(150),
            urgent_window: s(2),
            urgent_copies: 3,
            good_speed: 1 << 20,
            good_queue: 64,
            dead_after: 3,
            keep: s(7 * 86400),
            keep_max: s(90 * 86400),
            dropped: s(30 * 60),
            known_size: 300,
            connect_timeout: s(20),
            handshake_timeout: s(8),
            half_open: 100,
            reserve: 2000,
            repeat_after: s(1),
            start_queue: 32,
            trials: 5,
            top_share: 0.25,
            top_min: 10,
            silent_after: s(15),
            choked_after: s(30),
            prove_time: s(30),
            replace_every: s(2),
            ban_after: 2,
            keep_ends: 8 << 20,
            stall_after: s(5),
        }
    }
}

/// Обычные значения, как у TorrServer. Встроенный список трекеров приходит от сервера.
impl Default for Settings {
    fn default() -> Settings {
        Settings {
            cache_dir: None,
            cache_size: 64 << 20,
            read_ahead: 95,
            next_episode: 0, // при таком кэше сама не готовится
            clear_on_stop: false,
            peers_file: None,
            blocklist: None,
            port: 0,
            listen: None,
            own_port: 0,
            connections: 25,
            down_limit: 0,
            up_limit: 0,
            load_limit: 0,
            pace: None,
            upload: true,
            tcp: true,
            utp: true,
            utp_buffer: 4 << 20,
            dht: true,
            pex: true,
            lpd: true,
            lpd_ipv6: false,
            ipv6: false,
            upnp: true,
            encrypt: false,
            encrypt_incoming: false,
            plain_first: true,
            trackers: Trackers::Add,
            default_trackers: vec![],
            trackers_list: TrackersList::Auto,
            trackers_refresh: Duration::from_secs(12 * 3600),
            proxy: None,
            public_ipv4: PublicIp::Ask,
            public_ipv6: PublicIp::Ask,
            dns: Dns::Auto,
            tuning: Tuning::default(),
        }
    }
}

pub type Result<T> = std::result::Result<T, Error>;

#[derive(Debug)]
pub enum Error {
    /// Ссылку, хеш или .torrent не разобрать.
    BadLink,
    /// Файл по ссылке не получен: причина словами, без адреса.
    Link(String),
    NoTorrent,
    NoFile,
    /// Раздачу закрыли, пока её читали.
    Closed,
    /// Качалка этого пока не умеет.
    Unsupported(&'static str),
    Io(std::io::Error),
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        match self {
            Error::BadLink => f.write_str("wrong link"),
            Error::Link(why) => f.write_str(why),
            Error::NoTorrent => f.write_str("torrent not found"),
            Error::NoFile => f.write_str("file not found"),
            Error::Closed => f.write_str("torrent closed"),
            Error::Unsupported(s) => f.write_str(s),
            Error::Io(e) => e.fmt(f),
        }
    }
}

impl std::error::Error for Error {}

impl From<std::io::Error> for Error {
    fn from(e: std::io::Error) -> Error {
        Error::Io(e)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hash_text() {
        let s = "0123456789abcdef0123456789abcdef01234567";
        assert_eq!(s.parse::<Hash>().unwrap().to_string(), s);
        assert!("0123".parse::<Hash>().is_err());
        assert!("щ".repeat(20).parse::<Hash>().is_err());
    }
}
