package io.github.rustynail1355.torrserver;

import java.io.IOException;
import java.net.InetSocketAddress;
import java.net.ServerSocket;
import java.util.Locale;
import java.util.regex.Matcher;
import java.util.regex.Pattern;

/** Порт сервера: свободен ли он и как записан в torrserver.conf. Файл общий с веб-страницей, второго места для порта нет. */
final class Port {
    static final int USUAL = 8090;
    /** Порты ниже Android приложениям не даёт. */
    static final int MIN = 1024, MAX = 65535;

    private static final Pattern SECTION = Pattern.compile("^\\s*\\[([^\\]]*)\\].*");
    /**
     * Те же правила, что у сервера (crates/conf): регистр не важен, пояснение начинает решётка после пробела, значение
     * бывает и выражением. Группа 1 — решётка выключенной строки, как в образце, 3 — значение, 4 — пояснение.
     */
    private static final Pattern LINE = Pattern.compile("^\\s*(#?)(port\\s*=)(.*?)(\\s+#.*)?$", Pattern.CASE_INSENSITIVE);
    private static final String BOM = "\uFEFF";

    private Port() {}

    /** Порт из текста настроек. Строки нет, она выключена или в ней не число — обычный: настоящий покажет сам сервер. */
    static int read(String conf) {
        String[] lines = conf.split("\n", -1);
        int at = find(lines, false);
        if (at < 0) return USUAL;
        Matcher m = LINE.matcher(lines[at].replace("\r", ""));
        try {
            int port = m.matches() ? Integer.parseInt(m.group(3).trim()) : USUAL;
            return port > 0 && port <= MAX ? port : USUAL;
        } catch (NumberFormatException e) {
            return USUAL;
        }
    }

    /** Тот же текст с новым портом: пояснения и остальные строки остаются как были. */
    static String write(String conf, int port) {
        if (conf.startsWith(BOM)) return BOM + write(conf.substring(1), port);
        String[] lines = conf.split("\n", -1);
        int at = find(lines, false);
        if (at < 0) at = find(lines, true);
        if (at >= 0) {
            String end = lines[at].endsWith("\r") ? "\r" : "";
            Matcher m = LINE.matcher(lines[at].replace("\r", ""));
            if (m.matches()) {
                String was = m.group(3), gap = was.trim().isEmpty() ? " " : was.substring(0, was.indexOf(was.trim()));
                lines[at] = m.group(2) + gap + port + (m.group(4) == null ? "" : m.group(4)) + end;
            }
            return join(lines);
        }
        for (int i = 0; i < lines.length; i++) {
            if ("server".equals(section(lines[i]))) {
                lines[i] += "\nport = " + port;
                return join(lines);
            }
        }
        return "[server]\nport = " + port + "\n" + (conf.isEmpty() ? "" : "\n" + conf);
    }

    /** String.join появился только в Android 8. */
    private static String join(String[] lines) {
        StringBuilder b = new StringBuilder(lines[0]);
        for (int i = 1; i < lines.length; i++) b.append('\n').append(lines[i]);
        return b.toString();
    }

    /** Строка порта в разделе [server], не в [https] и не в [peers]. */
    private static int find(String[] lines, boolean off) {
        boolean server = false;
        for (int i = 0; i < lines.length; i++) {
            String s = section(lines[i]);
            if (s != null) server = s.equals("server");
            if (!server) continue;
            Matcher m = LINE.matcher(lines[i].replace("\r", ""));
            if (m.matches() && m.group(1).isEmpty() != off) return i;
        }
        return -1;
    }

    private static String section(String line) {
        Matcher m = SECTION.matcher(line.replace("\r", "").replace(BOM, ""));
        return m.matches() ? m.group(1).trim().toLowerCase(Locale.ROOT) : null;
    }

    static boolean free(int port) {
        try (ServerSocket s = new ServerSocket()) {
            // Без этого мешали бы уже закрытые соединения прежнего сервера; чужого слушателя видно и так.
            s.setReuseAddress(true);
            s.bind(new InetSocketAddress(port));
            return true;
        } catch (IOException e) {
            return false;
        }
    }

    /** Ближайший свободный порт выше этого; 0 — не нашли. 8091 не советуем: это обычный порт HTTPS. */
    static int near(int port) {
        for (int p = port + 1; p <= Math.min(port + 50, MAX); p++) if (p != 8091 && free(p)) return p;
        return 0;
    }
}
