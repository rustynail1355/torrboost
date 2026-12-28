package io.github.rustynail1355.torrserver;

import java.net.ServerSocket;

/** Запускает android/build.sh при каждой сборке APK: java -ea. */
public final class PortTest {
    private static void same(Object was, Object need) {
        if (!was.equals(need)) throw new AssertionError("вышло:\n" + was + "\nнужно:\n" + need);
    }

    public static void main(String[] a) throws Exception {
        String off = "[vars]\n#x = 1\n[server]\n#port         = 8090            # порт для плеера\n#listen = all\n[https]\n#port = 8091\n[peers]\nport = 50000\n";
        same(Port.read(off), 8090);
        String on = Port.write(off, 8123);
        same(on, off.replace("#port         = 8090 ", "port         = 8123 "));
        same(Port.read(on), 8123);
        same(Port.write(on, 9000), on.replace("8123", "9000"));
        // Включённая строка важнее выключенной, где бы та ни стояла.
        same(Port.write("[server]\n#port = 1\nport = 2\n", 3000), "[server]\n#port = 1\nport = 3000\n");
        same(Port.write("[server]\r\nport=8090\r\nx = 1\r\n", 8100), "[server]\r\nport=8100\r\nx = 1\r\n");
        same(Port.write("[server]\nlisten = all\n", 8100), "[server]\nport = 8100\nlisten = all\n");
        same(Port.write("[https]\nport = 8091\n", 8100), "[server]\nport = 8100\n\n[https]\nport = 8091\n");
        same(Port.write("", 8100), "[server]\nport = 8100\n");
        same(Port.read(""), 8090);
        same(Port.read("[server]\nport = так\n"), 8090);
        same(Port.read("[server]\nport = 99999\n"), 8090);
        same(Port.read("\uFEFF[Server]\nPort = 8200\n"), 8200);
        same(Port.write("\uFEFF[Server]\nPort = 8200\n", 8300), "\uFEFF[Server]\nPort = 8300\n");
        same(Port.write("[server]\nport = 8000 + 90 # сумма\n", 8123), "[server]\nport = 8123 # сумма\n");
        same(Port.write("[server]\nport = # пусто\n", 8123), "[server]\nport = 8123 # пусто\n");
        same(Port.write("[server]\n# port = так пишут порт\n", 8123), "[server]\nport = 8123\n# port = так пишут порт\n");
        same(Port.near(8090) == 8091, false);
        try (ServerSocket s = new ServerSocket(0)) {
            same(Port.free(s.getLocalPort()), false);
            same(Port.near(s.getLocalPort() - 1) == s.getLocalPort(), false);
        }
        System.out.println("порт: проверки прошли");
    }
}
