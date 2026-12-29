#!/usr/bin/env python3
"""Модуль mcp в сервере на Rust: сверка с TorrServer ответ в ответ и то, чего у TorrServer нет.

Запуск на стенде:
  ./iso.sh /t/mcp.py <TorrServer> <сборка>        сверка и свои проверки; код 0 — расхождений нет
  ./iso.sh /t/mcp.py --show <любой сервер>        только показать ответы
Намеренные отличия — в KNOWN: печатаются как «ИЗВЕСТНО» и в счёт не идут, пока наш ответ ровно тот, что ожидается.
"""
import base64, http.client, http.server, json, os, re, socket, sys, tempfile, threading, time
sys.path.insert(0, "/t")
import compare as C

H, LINK = C.HASH, f"http://127.0.0.1:{C.TRACK_PORT}/t.torrent"
OLD, NEW = "2025-06-18", "2026-07-28"
ACCEPT = {"Content-Type": "application/json", "Accept": "application/json, text/event-stream"}
META = {"io.modelcontextprotocol/protocolVersion": NEW, "io.modelcontextprotocol/clientCapabilities": {}, "io.modelcontextprotocol/clientInfo": {"name": "t", "version": "1"}}
bad = 0


def ok(name, good, why=""):
    global bad
    bad += not good; print("да " if good else "НЕТ", name, "" if good else str(why)[:1500], flush=True)


# Наша добавка к описанию сервера: где лежит инструкция. Есть ли она, проверяет protocol, для сверки убираем.
GUIDE = re.compile(r"(\\+n|\n)To install, configure or troubleshoot[^\"]*?no password\)\.")


def norm(s, r):
    st, h, d = r
    h = {k: v for k, v in h.items() if k not in ("date", "content-length", "transfer-encoding", "connection")}
    d = GUIDE.sub("", d.decode("utf8", "replace"))
    for a, b in ((str(s.port), "PORT"), (r'loaded_size(\\?)":\d+', r'loaded_size\1":N'), (r"Torrent (added|working|getting info)", "Torrent X"),
                 (r'(version\\?":\\?")(MatriX\.152|\d+\.\d+\.\d+)', r"\1V")): d = re.sub(a, b, d)
    return [st, h, d]


class Agent:
    def __init__(self, s): self.s, self.n = s, 0

    def raw(self, body, hd=None, method="POST", path="/mcp", drop=()):
        h = {k: v for k, v in {**ACCEPT, "MCP-Protocol-Version": OLD, **(hd or {})}.items() if k not in drop}
        return self.s.req(method, path, body.encode() if isinstance(body, str) else body, h, timeout=100)

    def rpc(self, method, params=None, hd=None, **more):
        self.n += 1; m = {"jsonrpc": "2.0", "id": self.n, "method": method, **more}
        if params is not None: m["params"] = params
        return self.raw(json.dumps(m), hd)

    def new(self, method, params=None, hd=None, name=None):
        h = {"MCP-Protocol-Version": NEW, "Mcp-Method": method, **({"Mcp-Name": name} if name else {}), **(hd or {})}
        return self.rpc(method, {**(params or {}), "_meta": META}, h)

    def tool(self, tool, **a): return self.rpc("tools/call", {"name": tool, "arguments": a})

    def out(self, tool, **a):
        """Разобранный ответ инструмента: (ошибка ли, данные или текст)."""
        r = self.tool(tool, **a)[2].decode(); r = json.loads(r.split("data: ", 1)[1])["result"]
        return bool(r.get("isError")), r.get("structuredContent", r["content"][0]["text"])


def protocol(s, out):
    a = Agent(s)
    for v in ("2024-11-05", "2025-03-26", OLD, "2025-11-25", NEW, "1999-01-01", "", "zzz"):
        out["знакомство " + v] = a.rpc("initialize", {"protocolVersion": v, "capabilities": {}, "clientInfo": {"name": "t", "version": "1"}}, {"MCP-Protocol-Version": OLD})
    out["знакомство без версии в заголовке"] = a.raw('{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-06-18","capabilities":{},"clientInfo":{"name":"t","version":"1"}}}', drop=("MCP-Protocol-Version",))
    out["знакомство без params"] = a.rpc("initialize"); out["знакомство params null"] = a.raw('{"jsonrpc":"2.0","id":1,"method":"initialize","params":null}')
    out["знакомство params пусто"] = a.rpc("initialize", {})
    out["готов"] = a.raw('{"jsonrpc":"2.0","method":"notifications/initialized"}'); out["готов с номером"] = a.rpc("notifications/initialized")
    out["отмена"] = a.raw('{"jsonrpc":"2.0","method":"notifications/cancelled","params":{"requestId":1}}')
    out["чужая весть"] = a.raw('{"jsonrpc":"2.0","method":"notifications/zzz"}')
    out["ping"] = a.rpc("ping"); out["ping без номера"] = a.raw('{"jsonrpc":"2.0","method":"ping"}'); out["ping params"] = a.rpc("ping", {})
    for i in ('"я"', "1.7", "null", "-5", "true", "[1]", '""', "12345678901234567"): out["номер " + i] = a.raw('{"jsonrpc":"2.0","id":%s,"method":"ping"}' % i)
    out["tools"] = a.rpc("tools/list"); out["tools params"] = a.rpc("tools/list", {}); out["tools cursor"] = a.rpc("tools/list", {"cursor": "zzz"}); out["tools cursor пусто"] = a.rpc("tools/list", {"cursor": ""})
    for m in ("prompts/list", "resources/list", "resources/templates/list", "zzz", "", "server/discover"): out["метод " + m] = a.rpc(m)
    for m, p in (("prompts/get", {"name": "x"}), ("resources/read", {"uri": "x"}), ("resources/subscribe", {"uri": "x"}), ("resources/unsubscribe", {"uri": "x"}), ("logging/setLevel", {"level": "info"}),
                 ("completion/complete", {"ref": {"type": "ref/prompt", "name": "x"}, "argument": {"name": "a", "value": "b"}}), ("completion/complete", {})): out[f"метод {m} {len(p)}"] = a.rpc(m, p); out[f"метод {m} без params"] = a.rpc(m)
    for n, b in (("пусто", ""), ("скобка", "{"), ("строка", '"a"'), ("число", "5"), ("null", "null"), ("версия", '{"jsonrpc":"1.0","id":1,"method":"ping"}'), ("без версии", '{"id":1,"method":"ping"}'), ("ответ", '{"jsonrpc":"2.0","id":1,"result":{}}'),
                 ("без метода", '{"jsonrpc":"2.0"}'), ("метод числом", '{"jsonrpc":"2.0","id":1,"method":5}'), ("пачка пусто", "[]"), ("пачка", '[{"jsonrpc":"2.0","id":1,"method":"ping"}]')): out["тело " + n] = a.raw(b)
    out["пачка в старой версии"] = a.raw('[{"jsonrpc":"2.0","id":1,"method":"ping"},{"jsonrpc":"2.0","method":"notifications/initialized"}]', {"MCP-Protocol-Version": "2025-03-26"})
    out["пачка без ответов"] = a.raw('[{"jsonrpc":"2.0","method":"notifications/initialized"}]', {"MCP-Protocol-Version": "2025-03-26"})
    ping = '{"jsonrpc":"2.0","id":1,"method":"ping"}'
    for m in ("GET", "DELETE", "PUT"): out["способ " + m] = a.raw(None, method=m)
    out["под адресом"] = a.raw(ping, path="/mcp/x"); out["под адресом GET"] = a.raw(None, method="GET", path="/mcp/x")
    for v in ("application/json", "text/event-stream", "*/*", "application/*, text/*", "Application/JSON;q=1,TEXT/event-stream", ""): out["Accept " + v] = a.raw(ping, {"Accept": v})
    out["без Accept"] = a.raw(ping, drop=("Accept",))
    for v in ("text/plain", "application/json; charset=utf-8", "APPLICATION/JSON", "application/json;;", ""): out["Content-Type " + v] = a.raw(ping, {"Content-Type": v})
    out["версия неизвестна"] = a.raw(ping, {"MCP-Protocol-Version": "2020-01-01"}); out["версия из будущего"] = a.raw(ping, {"MCP-Protocol-Version": "2099-01-01"}); out["продолжение"] = a.raw(ping, {"Last-Event-ID": "1"})
    # новый протокол: без знакомства, всё о клиенте — в каждом запросе
    out["новый discover"] = a.new("server/discover"); out["новый tools"] = a.new("tools/list"); out["новый ping"] = a.new("ping"); out["новый zzz"] = a.new("zzz")
    out["новый info"] = a.new("tools/call", {"name": "list_torrents", "arguments": {}}, name="list_torrents"); out["новый prompts"] = a.new("prompts/list"); out["новый нет инструмента"] = a.new("tools/call", {"name": "zzz"}, name="zzz")
    out["новый без Mcp-Method"] = a.rpc("tools/list", {"_meta": META}, {"MCP-Protocol-Version": NEW}); out["новый чужой Mcp-Method"] = a.new("tools/list", hd={"Mcp-Method": "ping"})
    out["новый без Mcp-Name"] = a.new("tools/call", {"name": "list_torrents"}); out["новый чужой Mcp-Name"] = a.new("tools/call", {"name": "list_torrents"}, name="zzz")
    out["новый без _meta"] = a.rpc("tools/list", {}, {"MCP-Protocol-Version": NEW, "Mcp-Method": "tools/list"}); out["новый в старом заголовке"] = a.rpc("tools/list", {"_meta": META})
    out["новый без заголовка"] = a.raw(json.dumps({"jsonrpc": "2.0", "id": 1, "method": "tools/list", "params": {"_meta": META}}), drop=("MCP-Protocol-Version",))
    out["новый без возможностей"] = a.rpc("tools/list", {"_meta": {k: v for k, v in META.items() if "Cap" not in k}}, {"MCP-Protocol-Version": NEW, "Mcp-Method": "tools/list"})
    out["новый неверный клиент"] = a.rpc("tools/list", {"_meta": {**META, "io.modelcontextprotocol/clientInfo": 5}}, {"MCP-Protocol-Version": NEW, "Mcp-Method": "tools/list"})
    out["новый 2099"] = a.rpc("tools/list", {"_meta": {**META, "io.modelcontextprotocol/protocolVersion": "2099-01-01"}}, {"MCP-Protocol-Version": "2099-01-01", "Mcp-Method": "tools/list"})
    out["подписка по-старому"] = a.rpc("subscriptions/listen", {"notifications": {}}); out["подписка по-старому без списка"] = a.rpc("subscriptions/listen", {}); out["подписка по-старому без params"] = a.rpc("subscriptions/listen")
    out["подписка ни на что"] = a.new("subscriptions/listen", {"notifications": {}}); out["подписка без списка"] = a.new("subscriptions/listen", {})
    c = http.client.HTTPConnection("127.0.0.1", s.port, timeout=3); m = {"jsonrpc": "2.0", "id": 7, "method": "subscriptions/listen", "params": {"notifications": {"toolsListChanged": True, "promptsListChanged": True}, "_meta": META}}
    c.request("POST", "/mcp", json.dumps(m), {**ACCEPT, "MCP-Protocol-Version": NEW, "Mcp-Method": "subscriptions/listen"}); r = c.getresponse(); got = b""
    try:
        while True: got += r.read1(4096) or (_ for _ in ()).throw(EOFError)
    except TimeoutError: end = b"<open>"
    except EOFError: end = b"<closed>"
    out["подписка"] = (r.status, {k.lower(): v for k, v in r.getheaders()}, got + end); c.close()


def tools(s, out):
    a = Agent(s); call = a.tool
    # проверка полей до самого инструмента
    out["нет инструмента"] = call("zzz"); out["без имени"] = a.rpc("tools/call", {}); out["без params"] = a.rpc("tools/call"); out["имя числом"] = a.rpc("tools/call", {"name": 5})
    out["без arguments"] = a.rpc("tools/call", {"name": "list_torrents"}); out["arguments null"] = a.rpc("tools/call", {"name": "list_torrents", "arguments": None})
    out["arguments списком"] = a.rpc("tools/call", {"name": "list_torrents", "arguments": []}); out["arguments строкой"] = a.rpc("tools/call", {"name": "list_torrents", "arguments": "x"})
    for n, t, f in (("нет обязательного", "get_torrent", {}), ("нет двух", "get_play_url", {}), ("нет одного из двух", "get_play_url", {"hash": H}), ("лишнее", "list_torrents", {"zzz": 1}), ("не строка", "get_torrent", {"hash": 5}),
                    ("null вместо строки", "get_torrent", {"hash": None}), ("дробное число", "get_play_url", {"hash": H, "file_index": 1.5}), ("целое с точкой", "get_play_url", {"hash": "a" * 40, "file_index": 1.0}), ("число строкой", "get_play_url", {"hash": H, "file_index": "1"}),
                    ("save строкой", "add_torrent", {"link": "x", "save": "да"}), ("save null", "add_torrent", {"link": "", "save": None}), ("title списком", "update_torrent", {"hash": H, "title": []}), ("title null", "update_torrent", {"hash": "a" * 40, "title": None}),
                    ("timecode строкой", "mark_viewed", {"hash": H, "file_index": 1, "timecode": "x"}), ("limit словарём", "search_torrents", {"query": "a", "limit": {}}), ("limit true", "search_torrents", {"query": "a", "limit": True}), ("регистр", "get_torrent", {"Hash": H})): out["поля: " + n] = call(t, **f)
    out["info"] = call("get_server_info")
    for n, h in (("через прокси", {"X-Forwarded-Proto": "https", "X-Forwarded-Host": "tv.example"}), ("два прокси", {"X-Forwarded-Proto": "HTTPS, http", "X-Forwarded-Host": "a.example, b.example"})): out["info " + n] = a.rpc("tools/call", {"name": "get_server_info", "arguments": {}}, h)
    out["пусто"] = call("list_torrents"); out["дальше пусто"] = call("get_next_unwatched"); out["отметок пусто"] = call("list_viewed")
    out["добавить мусор"] = call("add_torrent", link="мусор"); out["добавить пустое"] = call("add_torrent", link="  "); out["добавить file"] = call("add_torrent", link="file:///etc/hostname"); out["добавить torrs"] = call("add_torrent", link="TORRS://zzz")
    out["не сохранять"] = call("add_torrent", link=LINK, save=False); out["список 1"] = call("list_torrents"); call("remove_torrent", hash=H); time.sleep(1)
    out["добавить"] = call("add_torrent", link=f" {LINK} ", title="Сериал <&> S01E02", category="tv", poster="http://p/1.jpg?a=1&b=2")
    for k, f in (("всё", {}), ("all", {"category": "all"}), ("tv", {"category": " TV "}), ("movie", {"category": "movie"}), ("без вида", {"category": "uncategorized"}), ("поиск", {"search": "СЕРИАЛ"}), ("мимо", {"search": "zzz"})): out["список " + k] = call("list_torrents", **f)
    for t in ("get_torrent", "get_playlist_url", "list_viewed", "drop_torrent", "remove_torrent"):
        if t[:4] in ("get_", "list"): out[t] = call(t, hash=H); out[t + " большими"] = call(t, hash=H.upper())
        out[t + " нет"] = call(t, hash="a" * 40); out[t + " мусор"] = call(t, hash="x y&z")
    out["playlist всех"] = call("get_playlist_url"); out["playlist вида"] = call("get_playlist_url", category="a b&я/~*")
    for i in (1, 2, 3, 99, 0, -1): out[f"play {i}"] = call("get_play_url", hash=H, file_index=i)
    out["дальше"] = call("get_next_unwatched"); out["отметить"] = call("mark_viewed", hash=H, file_index=1, timecode=12.5); out["отметки"] = call("list_viewed"); out["отметки раздачи"] = call("list_viewed", hash=H)
    out["дальше 2"] = call("get_next_unwatched", hash=H); out["дальше мимо"] = call("get_next_unwatched", query="zzz", category="tv"); out["дальше по файлу"] = call("get_next_unwatched", query=".mkv", category="all"); out["дальше movie"] = call("get_next_unwatched", query="сериал", category="movie")
    out["отметить нет файла"] = call("mark_viewed", hash=H, file_index=99); out["отметить 0"] = call("mark_viewed", hash=H, file_index=0); out["отметить мусор"] = call("mark_viewed", hash="x", file_index=1); out["раздача с отметкой"] = call("get_torrent", hash=H)
    for i in (2, 3, 4, 5): call("mark_viewed", hash=H, file_index=i)
    out["всё просмотрено"] = call("get_next_unwatched", hash=H)
    out["снять"] = call("unmark_viewed", hash=H, file_index=1); out["снять все"] = call("unmark_viewed", hash=H); out["снять -1"] = call("unmark_viewed", hash=H, file_index=-1); out["снять мусор"] = call("unmark_viewed", hash="x"); out["отметок нет"] = call("list_viewed"); out["отметок у раздачи нет"] = call("list_viewed", hash=H)
    out["изменить"] = call("update_torrent", hash=H, title="Другое"); out["изменить пусто"] = call("update_torrent", hash=H, title="", poster="", category="movie"); out["ничего не менять"] = call("update_torrent", hash=H); out["изменить нет"] = call("update_torrent", hash="a" * 40, title="x"); out["изменить мусор"] = call("update_torrent", hash="x")
    for q in ({"query": "abc"}, {"query": " "}, {"query": "a", "source": "rutor"}, {"query": "a", "source": "TORZNAB "}, {"query": "a", "source": "zzz"}): out[f"поиск {q}"] = call("search_torrents", **q)
    call("update_torrent", hash=H, title="Сериал", category="tv")
    out["закрыть"] = call("drop_torrent", hash=H); time.sleep(1); out["список из базы"] = call("list_torrents"); out["дальше из базы"] = call("get_next_unwatched", query="сериал")
    call("drop_torrent", hash=H); time.sleep(1); out["открыть из базы"] = call("get_torrent", hash=H)
    call("drop_torrent", hash=H); time.sleep(1); out["play из базы"] = call("get_play_url", hash=H, file_index=1)
    call("drop_torrent", hash=H); time.sleep(1); out["изменить в базе"] = call("update_torrent", hash=H, title="В базе")
    out["удалить"] = call("remove_torrent", hash=H.upper()); time.sleep(1); out["удалить ещё"] = call("remove_torrent", hash=H); out["в конце"] = call("list_torrents")


ASKED = []


class Jackett(http.server.BaseHTTPRequestHandler):
    mode = ""

    def do_GET(self):
        ASKED.append(self.path); own = "http://127.0.0.1:18210/dl?apikey=KEYjackett"
        if self.mode == "500": self.send_response(500); self.end_headers(); return self.wfile.write(own.encode())
        item = "".join(f"<item><title>Фильм &lt;{i}&gt;</title><size>{i * 1000000}</size><link>http://127.0.0.1:18210/dl/{i}?jackett_apikey=KEYjackett</link><jackettindexer id='x'>trk</jackettindexer>"
                       + (f"<attr name='magneturl' value='magnet:?xt=urn:btih:{i:040x}&amp;dn=x'/>" if i % 2 and not self.mode else f"<attr name='magneturl' value='{own}'/>" if self.mode else "") + f"<attr name='seeders' value='{i}'/><attr name='peers' value='2'/></item>" for i in range(60))
        self.send_response(200); self.end_headers(); self.wfile.write(f"<rss><channel>{item}</channel></rss>".encode())
    def log_message(self, *a): pass


def search(s, out):
    a = Agent(s); sets = json.loads(s.req("POST", "/settings", {"action": "get"})[2])
    sets.update(EnableTorznabSearch=True, TorznabUrls=[{"Host": "http://127.0.0.1:18210", "Key": "SECRETone", "Name": "J"}], TMDBSettings={**(sets.get("TMDBSettings") or {}), "APIKey": "SECRETtwo"}, TrackTimecode=not sets.get("TrackTimecode"))
    s.req("POST", "/settings", {"action": "set", "sets": sets}); time.sleep(1)
    out["info с поиском"] = a.tool("get_server_info")
    for q in ({}, {"limit": 3}, {"limit": 500}, {"limit": -1}, {"source": "torznab", "limit": 1}, {"source": "rutor"}): out[f"найти {q}"] = a.tool("search_torrents", query="фильм 100% +a", **q)


PARTS = {"protocol": protocol, "tools": tools, "search": search}
# Что расходится нарочно: почему и какая часть нашего ответа обязана быть.
GO = "у TorrServer это слова разборщика Go"
KNOWN = {
    **{k: ("предел в 5000 файлов назван в описании", "files lists at most 5000 entries") for k in ("tools", "tools params", "tools cursor пусто", "новый tools")},
    "номер true": (GO, "invalid ID type"), "номер [1]": (GO, "invalid ID type"), "тело скобка": (GO, "malformed payload: unmarshaling jsonrpc message: "), "тело строка": (GO, "it is not an object"),
    "тело число": (GO, "it is not an object"), "тело метод числом": (GO, "method is not a string"), "имя числом": (GO, "name must be a string"), "arguments списком": (GO, "it is not an object"),
    "arguments строкой": (GO, "it is not an object"), "поля: null вместо строки": (GO, 'has type \\"null\\", want \\"string\\"'), "поля: limit словарём": (GO, 'has type \\"object\\", want \\"integer\\"'),
    "номер 12345678901234567": ("TorrServer портит длинные номера", '"id": 12345678901234567,'), "добавить мусор": ("слова ошибки нашего сервера", "error parse link: wrong link"),
    "добавить file": ("файлы с диска сервер не открывает", "error parse link: wrong link"), "добавить torrs": ("слова ошибки нашего сервера", "error parse torrshash: wrong data"),
    "открыть из базы": ("TorrServer теряет вид раздачи, пока открывает её", '\\"category\\":\\"tv\\"'),
}


def run(part, binary, port):
    root = tempfile.mkdtemp()
    os.makedirs(root + "/cfg"); open(root + "/cfg/torrserver.conf", "w").write("[modules]\nmcp = yes\n")
    s = C.Srv(binary, port, port + 200, root); out = {}
    try: PARTS[part](s, out)
    finally: s.stop()
    return {k: norm(s, r) for k, r in out.items()}, open(root + "/out.log", encoding="utf8", errors="replace").read()


def guide(our):
    s = srv(our, "[modules]\nmcp = yes\n")
    try: return b"/llms.txt" in Agent(s).rpc("initialize", {"protocolVersion": OLD, "capabilities": {}, "clientInfo": {"name": "t", "version": "1"}})[2] and s.req("GET", "/llms.txt")[2][:2] == b"# "
    finally: s.stop()


def main():
    for port, h in ((C.TRACK_PORT, C.Track), (18210, Jackett)):
        srv = http.server.ThreadingHTTPServer(("127.0.0.1", port), h); srv.daemon_threads = True; threading.Thread(target=srv.serve_forever, daemon=True).start()
    cut = int(os.environ.get("CUT", 900)); args = [a for a in sys.argv[1:] if a != "--show"]
    if "--show" in sys.argv:
        for p in args[1:] or PARTS:
            for k, r in run(p, os.path.abspath(args[0]), 18096)[0].items(): print(f"{p} | {k}\n    {r[0]} {json.dumps(r[1], ensure_ascii=False)}\n    {r[2]!r}")
        return

    stock, our = (os.path.abspath(x) for x in args[:2]); parts = args[2:] or list(PARTS) + ["own"]
    for p in [x for x in parts if x in PARTS]:
        port = 18096; got = [None, None]
        for n, b in enumerate((stock, our)): got[n] = run(p, b, port)[0]
        if p == "protocol": ok("описание ведёт к инструкции", guide(our))
        if p == "protocol": ok("TorrServer отвечает по делу", all(got[0][k][0] == 200 for k in ("ping", "tools", "новый tools")))
        for k, w in got[0].items():
            a, b = shape(w), shape(got[1].get(k, [0, {}, "нет"]))
            if a == b: ok(f"{p} | {k}", True); continue
            why, part = KNOWN.get(k, ("", None))
            if part and part in json.dumps(b[2], ensure_ascii=False) and a[:2] == b[:2]: print("ИЗВЕСТНО", k, "—", why, flush=True); continue
            ok(f"{p} | {k}", False, f"\n   TorrServer {short(a, b)}\n   наш        {short(b, a)}")
    if "own" in parts: own(our)
    print("расхождений", bad); sys.exit(bad > 0)


def shape(r):
    """Ответ для сравнения: события — разобранным JSON, порядок полей не важен."""
    st, h, d = r
    if d.startswith("event:") or d.startswith("{"):
        ev = []
        for x in d.split("\n"):
            x = x[6:] if x.startswith("data: ") else x
            try: ev.append(json.loads(x))
            except ValueError: ev.append(x)
        d = ev
    return [st, h, d]


def short(a, b):
    """Только место, где ответы расходятся."""
    if a[0] != b[0] or a[1] != b[1]: return str(a)[:700]
    x, y = json.dumps(a[2], ensure_ascii=False, sort_keys=True), json.dumps(b[2], ensure_ascii=False, sort_keys=True)
    n = next((i for i, (p, q) in enumerate(zip(x, y)) if p != q), min(len(x), len(y)))
    return x[max(0, n - 120):n + 250]


def srv(our, conf, port=18096, users=None):
    root = tempfile.mkdtemp(); os.makedirs(root + "/cfg"); open(root + "/cfg/torrserver.conf", "w").write(conf)
    if users: open(root + "/cfg/accs.db", "w").write(json.dumps(users))
    s = C.Srv(our, port, port + 200, root); s.log = root + "/out.log"; return s


SECRETS = ("SECRETone", "SECRETtwo", "KEYjackett")


def own(our):
    """То, чего у TorrServer нет: чужой сайт, пароль, только чтение, ключи, выключение на ходу."""
    ping = '{"jsonrpc":"2.0","id":1,"method":"ping"}'
    s = srv(our, "")
    try: ok("по умолчанию выключен: 404", Agent(s).raw(ping)[0] == 404)
    finally: s.stop()

    s = srv(our, "[modules]\nmcp = yes\n"); a = Agent(s)
    try:
        for n, h in (("Origin", {"Origin": "http://evil.example"}), ("Referer", {"Referer": "http://evil.example/x"}), ("Sec-Fetch-Site", {"Sec-Fetch-Site": "cross-site"})): ok(f"чужой сайт, {n}: 403", a.raw(ping, h)[0] == 403)
        ok("своя страница", a.raw(ping, {"Origin": f"http://127.0.0.1:{s.port}"})[0] == 200)
        ok("чужой сайт под адресом: 403", a.raw(ping, {"Origin": "http://evil.example"}, path="/mcp/x")[0] == 403)
        ok("чужое имя в Host", a.raw(ping, {"Host": "evil.example"})[0] in (403, 421))
        ok("пачка больше 50", a.raw("[" + ",".join([ping] * 51) + "]", {"MCP-Protocol-Version": "2025-03-26"})[0] == 400)
        ok("тело больше 1 МБ", a.raw(" " * (1 << 20) + ping)[0] == 413)
        ok("глубокий JSON не роняет", a.raw("[" * 100000)[0] == 400 and a.raw(ping)[0] == 200)
        deep = lambda n: '{"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"list_torrents","arguments":' + '{"a":' * n + "1" + "}" * n + "}}"
        ok("вложенный JSON не роняет", [a.raw(deep(n))[0] for n in (100, 120, 124, 5000)][::3] == [200, 400] and a.raw(ping)[0] == 200)
        mem = lambda: int(re.search(r"VmHWM:\s+(\d+)", open(f"/proc/{s.p.pid}/status").read())[1]) // 1024
        big = '{"jsonrpc":"2.0","id":1,"method":"ping","params":[' + ",".join(['{"":0}'] * 140000) + "]}"; m0 = mem(); a.raw(big); m1 = mem(); print(f"   память на разбор 1 МБ мелочи: {m0} → {m1} МБ"); ok("разбор большого тела до 150 МБ", m1 - m0 < 150, m1 - m0)
        # выключение, пока ждём описание раздачи, которой нет в сети, и пока открыта подписка
        got = []; magnet = "magnet:?xt=urn:btih:" + "b" * 40
        def slow(): t = time.time(); r = a.tool("add_torrent", link=magnet); got.append((time.time() - t, r))
        t = threading.Thread(target=slow); t.start(); time.sleep(3); ok("просьба правда ждёт", t.is_alive(), got)
        c = http.client.HTTPConnection("127.0.0.1", s.port, timeout=15); m = {"jsonrpc": "2.0", "id": 7, "method": "subscriptions/listen", "params": {"notifications": {"toolsListChanged": True}, "_meta": META}}
        c.request("POST", "/mcp", json.dumps(m), {**ACCEPT, "MCP-Protocol-Version": NEW, "Mcp-Method": "subscriptions/listen"}); r = c.getresponse(); d = r.read1(4096); ok("подписка принята", r.status == 200 and b"acknowledged" in d, d)
        cpu = lambda: sum(map(int, open(f"/proc/{s.p.pid}/stat").read().rsplit(") ", 1)[1].split()[11:13])) / os.sysconf("SC_CLK_TCK")
        u = cpu(); time.sleep(3); u = cpu() - u; ok("открытая подписка не занимает процессор", u < 0.6, u)
        was = time.time(); s.req("POST", "/modules", {"action": "set", "id": "mcp", "enabled": False}); off = time.time() - was
        if Agent(s).raw(ping)[0] != 404: print("   /modules:", s.req("GET", "/modules")[2][:300])
        ok("выключается сразу, хотя просьба ждёт", off < 3, off); t.join(10); ok("ожидание прервано", bool(got) and 2.5 < got[0][0] < 12, got)
        try: end = r.read1(4096) == b""
        except Exception as e: end = not isinstance(e, TimeoutError)
        ok("подписка закрыта", end); c.close(); ok("выключен: 404", a.raw(ping)[0] == 404)
    finally: s.stop()

    # выключение и уход клиента посреди пачки: остальное не выполняется
    add = lambda c: {"jsonrpc": "2.0", "id": 1, "method": "tools/call", "params": {"name": "add_torrent", "arguments": {"link": "magnet:?xt=urn:btih:" + c * 40}}}
    last = {"jsonrpc": "2.0", "id": 2, "method": "tools/call", "params": {"name": "add_torrent", "arguments": {"link": LINK}}}; old = {"MCP-Protocol-Version": "2025-03-26"}
    for how in ("клиент ушёл", "выключен"):
        s = srv(our, "[modules]\nmcp = yes\n"); a = Agent(s)
        try:
            c = http.client.HTTPConnection("127.0.0.1", s.port, timeout=30); c.request("POST", "/mcp", json.dumps([add("c"), add("d"), last]), {**ACCEPT, **old}); time.sleep(3); was = time.time()
            if how == "выключен": s.req("POST", "/modules", {"action": "set", "id": "mcp", "enabled": False}); ok("пачка: выключается быстро", time.time() - was < 5, time.time() - was)
            c.close(); time.sleep(4); have = [t["hash"] for t in json.loads(s.req("POST", "/torrents", {"action": "list"})[2])]
            ok(f"пачка, {how}: остальное не выполнено", "c" * 40 in have and H not in have, have)
        finally: s.stop()

    s = srv(our, "[modules]\nmcp = yes\npassword = yes\n", users={"u": "СЕКРЕТ3"}); a = Agent(s)
    try:
        auth = lambda p: {"Authorization": "Basic " + base64.b64encode(f"u:{p}".encode()).decode()}
        ok("без пароля: 401", a.raw(ping)[0] == 401); ok("неверный пароль: 401", a.raw(ping, auth("x"))[0] == 401); ok("с паролем", a.raw(ping, auth("СЕКРЕТ3"))[0] == 200)
        r = a.rpc("tools/call", {"name": "get_server_info", "arguments": {}}, auth("СЕКРЕТ3"))[2].decode(); ok("сказано, что пароль нужен", '"auth_required":true' in r); ok("пароля в ответе нет", "СЕКРЕТ3" not in r)
    finally: s.stop()

    s = srv(our, "[server]\nread_only = yes\n\n[modules]\nmcp = yes\n"); a = Agent(s)
    try:
        for t, f in (("add_torrent", {"link": LINK}), ("update_torrent", {"hash": H}), ("remove_torrent", {"hash": H}), ("mark_viewed", {"hash": H, "file_index": 1}), ("unmark_viewed", {"hash": H})):
            ok(f"только чтение: {t}", a.out(t, **f) == (True, "server is in read-only mode"), a.tool(t, **f))
        ok("только чтение: сказано", a.out("get_server_info")[1]["read_only"] is True)
    finally: s.stop()

    s = srv(our, "[modules]\nmcp = yes\nviewed = no\n"); a = Agent(s)
    try:
        ok("отметки выключены: список пуст", a.out("list_viewed") == (False, {"count": 0, "viewed": []})); ok("отметки выключены: ошибка", a.out("mark_viewed", hash=H, file_index=1)[0])
        a.tool("add_torrent", link=LINK); ok("отметки выключены: раздача видна", len(a.out("get_torrent", hash=H)[1]["files"]) > 0)
        a.tool("remove_torrent", hash=H); time.sleep(1); ok("удаление видно в журнале, ссылка — нет", f"{H} удалена по просьбе" in open(s.log, encoding="utf8", errors="replace").read() and LINK not in open(s.log, encoding="utf8", errors="replace").read())
    finally: s.stop()

    s = srv(our, "[modules]\nmcp = yes\n"); out = {}
    try:
        search(s, out); tools(s, out)
        text = lambda: json.dumps([r[2].decode("utf8", "replace") for r in out.values()], ensure_ascii=False) + open(s.log, encoding="utf8", errors="replace").read()
        ok("поиск спрашивал с ключом", any("SECRETone" in p for p in ASKED), ASKED)
        Jackett.mode = "500"; out["сломан"] = Agent(s).tool("search_torrents", query="сломан"); Jackett.mode = "prowlarr"; out["prowlarr"] = Agent(s).tool("search_torrents", query="ключ", limit=3)
        ok("prowlarr: найдено, но без адреса с ключом", b'"count":3' in out["prowlarr"][2] and b"magnet" not in out["prowlarr"][2], out["prowlarr"])
        time.sleep(1); ok("ключей нет ни в ответах, ни в журнале", not any(k in text() for k in SECRETS)); ok("поиск что-то нашёл", "magnet:?xt" in text())
    finally: s.stop()


main()
