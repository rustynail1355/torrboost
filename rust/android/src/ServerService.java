package io.github.rustynail1355.torrserver;

import android.app.Notification;
import android.app.NotificationChannel;
import android.app.NotificationManager;
import android.app.PendingIntent;
import android.app.Service;
import android.content.Context;
import android.content.Intent;
import android.net.wifi.WifiManager;
import android.os.Build;
import android.os.Handler;
import android.os.IBinder;
import android.os.Looper;
import android.os.PowerManager;
import android.os.SystemClock;
import android.util.Log;
import java.io.BufferedReader;
import java.io.File;
import java.io.FileInputStream;
import java.io.FileOutputStream;
import java.io.IOException;
import java.io.InputStream;
import java.io.InputStreamReader;
import java.nio.charset.StandardCharsets;
import java.util.Scanner;
import java.util.regex.Matcher;
import java.util.regex.Pattern;

/** Держит программу сервера запущенной. Сам сервер — отдельный процесс, здесь только запуск, остановка и присмотр. */
public final class ServerService extends Service {
    enum Phase { OFF, STARTING, ON, FAILED, STOPPING }

    private static final String TAG = "TorrServerBoost";
    private static final String STOP = "stop", RESTART = "restart";
    private static final Pattern LISTENS = Pattern.compile("^(?!.*HTTPS).*слушает .*:(\\d+)$");
    /** Паузы между перезапусками растут от первой до второй. */
    private static final long PAUSE = 2_000, PAUSE_MAX = 60_000;
    /** Сервер прощается сам не дольше 20 секунд. */
    private static final long STOP_MAX = 22_000;
    /** Журнал может быть направлен в файл, тогда строки «слушает» мы не увидим: столько ждём и верим, что работает. */
    private static final long QUIET = 10_000;

    // Экран живёт в том же процессе и читает это напрямую.
    static volatile Phase phase = Phase.OFF;
    static volatile String trouble = "";
    static volatile int port = Port.USUAL;

    private final Handler main = new Handler(Looper.getMainLooper());
    private Runner runner;
    /** Нажали «Запустить», пока прежний сервер ещё останавливается. */
    private boolean again;
    private boolean destroyed;
    /** Номер последней просьбы: служба не должна закрыться, если за ней уже стоит новая. */
    private int asked;
    private PowerManager.WakeLock wake;
    private WifiManager.WifiLock wifi;
    private WifiManager.MulticastLock multicast;

    static boolean wanted(Context c) {
        return c.getSharedPreferences("app", MODE_PRIVATE).getBoolean("on", false);
    }

    private static void want(Context c, boolean on) {
        c.getSharedPreferences("app", MODE_PRIVATE).edit().putBoolean("on", on).apply();
    }

    static void start(Context c) {
        want(c, true);
        send(c, new Intent(c, ServerService.class));
    }

    static void stop(Context c) {
        want(c, false);
        send(c, new Intent(c, ServerService.class).setAction(STOP));
    }

    private static void send(Context c, Intent i) {
        try {
            if (Build.VERSION.SDK_INT >= 26) c.startForegroundService(i);
            else c.startService(i);
        } catch (RuntimeException e) {
            // Система не разрешила запуск из фона: сервер поднимется, когда откроют приложение.
            Log.e(TAG, "служба не запустилась", e);
        }
    }

    @Override
    public IBinder onBind(Intent i) {
        return null;
    }

    @Override
    public int onStartCommand(Intent i, int flags, int id) {
        asked = id;
        try {
            startForeground(1, notification());
        } catch (RuntimeException e) {
            Log.e(TAG, "фоновая служба запрещена", e);
            stopSelf(id);
            return START_NOT_STICKY;
        }
        // Без намерения службу поднимает сама система, после того как ей не хватило памяти.
        boolean stop = i == null ? !wanted(this) : STOP.equals(i.getAction());
        if (stop) {
            again = false;
            if (runner == null) finish();
            else runner.quit();
            return START_NOT_STICKY;
        }
        if (runner != null && i != null && RESTART.equals(i.getAction())) runner.quit();
        if (runner == null) launch();
        else if (runner.quitting) again = true;
        return START_STICKY;
    }

    @Override
    public void onDestroy() {
        destroyed = true;
        if (runner != null) runner.quit();
        unlock();
    }

    private void launch() {
        lock();
        phase = Phase.STARTING;
        runner = new Runner();
        runner.start();
    }

    /** Процесс сервера закончился, и поднимать его снова не нужно. */
    private void ended() {
        runner = null;
        // Рядом уже могла начать работу новая служба: её состояние не трогаем.
        if (destroyed) return;
        if (again) {
            again = false;
            launch();
        } else {
            finish();
        }
    }

    private void finish() {
        phase = Phase.OFF;
        unlock();
        stopForeground(true);
        stopSelf(asked);
    }

    /** Экран погас, а сервер нужен плеерам на других устройствах. */
    private void lock() {
        if (wake != null) return;
        wake = getSystemService(PowerManager.class).newWakeLock(PowerManager.PARTIAL_WAKE_LOCK, TAG + ":server");
        wake.acquire();
        WifiManager w = (WifiManager) getApplicationContext().getSystemService(WIFI_SERVICE);
        if (w == null) return;
        wifi = w.createWifiLock(WifiManager.WIFI_MODE_FULL_HIGH_PERF, TAG);
        wifi.acquire();
        // Без него Android не отдаёт приложениям групповые пакеты: их ждут discovery и dlna полной версии.
        multicast = w.createMulticastLock(TAG);
        multicast.acquire();
    }

    private void unlock() {
        if (wake != null) wake.release();
        if (wifi != null) wifi.release();
        if (multicast != null) multicast.release();
        wake = null;
        wifi = null;
        multicast = null;
    }

    private Notification notification() {
        Notification.Builder b;
        if (Build.VERSION.SDK_INT >= 26) {
            NotificationChannel ch = new NotificationChannel("server", getString(R.string.channel), NotificationManager.IMPORTANCE_LOW);
            getSystemService(NotificationManager.class).createNotificationChannel(ch);
            b = new Notification.Builder(this, "server");
        } else {
            b = new Notification.Builder(this);
        }
        PendingIntent open = PendingIntent.getActivity(this, 0, new Intent(this, MainActivity.class), PendingIntent.FLAG_IMMUTABLE);
        return b.setSmallIcon(R.drawable.play).setContentTitle(getString(R.string.app_name)).setContentText(getString(R.string.notification))
                .setContentIntent(open).setOngoing(true).build();
    }

    private static File dir(Context c) {
        File dir = new File(c.getFilesDir(), "server");
        dir.mkdirs();
        return dir;
    }

    private static String text(InputStream in) throws IOException {
        try (Scanner s = new Scanner(in, "UTF-8").useDelimiter("\\A")) {
            String text = s.hasNext() ? s.next() : "";
            // Scanner об ошибке чтения молчит, а запись обрезанного текста стёрла бы остальные настройки.
            if (s.ioException() != null) throw s.ioException();
            return text;
        }
    }

    /** Файл настроек, а если он пропал или пуст — его копия: её при запуске взял бы и сам сервер. */
    private static String conf(Context c) throws IOException {
        for (String name : new String[] {"torrserver.conf", "torrserver.conf.last"}) {
            File f = new File(dir(c), name);
            if (f.length() == 0) continue;
            String text = text(new FileInputStream(f));
            if (!text.trim().isEmpty()) return text;
        }
        return "";
    }

    /** Язык приложения: на нём и образец настроек. */
    private static String lang(Context c) {
        return c.getResources().getConfiguration().getLocales().get(0).getLanguage();
    }

    static String busy(Context c, int port) {
        int near = Port.near(port);
        return near == 0 ? c.getString(R.string.busy, port) : c.getString(R.string.busy_try, port, near);
    }

    static int savedPort(Context c) {
        try {
            return Port.read(conf(c));
        } catch (IOException e) {
            return Port.USUAL;
        }
    }

    /** Пишет порт в файл настроек, оттуда его видит и веб-страница. Работающий сервер перезапускается. */
    static void setPort(Context c, int port) throws IOException {
        File to = new File(dir(c), "torrserver.conf"), tmp = new File(dir(c), "torrserver.conf.app");
        String text = conf(c);
        // Сервер ещё ни разу не поднялся и образец с пояснениями не положил: берём такой же из APK.
        if (text.isEmpty()) text = text(c.getAssets().open(lang(c).equals("ru") ? "torrserver.ru.conf" : "torrserver.conf"));
        try (FileOutputStream o = new FileOutputStream(tmp)) {
            o.write(Port.write(text, port).getBytes(StandardCharsets.UTF_8));
            o.getFD().sync();
        }
        if (!tmp.renameTo(to)) throw new IOException("torrserver.conf");
        if (wanted(c)) send(c, new Intent(c, ServerService.class).setAction(RESTART));
    }

    private final class Runner extends Thread {
        volatile boolean quitting;
        private Process process;

        Runner() {
            super("server");
        }

        /** Просим по-хорошему, чтобы сервер дописал свои файлы; не ушёл вовремя — снимаем. */
        synchronized void quit() {
            if (quitting) return;
            quitting = true;
            phase = Phase.STOPPING;
            notifyAll();
            Process p = process;
            if (p == null) return;
            p.destroy();
            if (Build.VERSION.SDK_INT >= 26) main.postDelayed(p::destroyForcibly, STOP_MAX);
        }

        private synchronized void begin(File dir) throws IOException {
            if (quitting) return;
            ProcessBuilder b = new ProcessBuilder(getApplicationInfo().nativeLibraryDir + "/libtorrserver.so", "--path", dir.getPath());
            b.directory(dir).redirectErrorStream(true);
            b.environment().put("HOME", dir.getPath());
            b.environment().put("LANG", lang(ServerService.this));
            b.environment().put("TMPDIR", getCacheDir().getPath());
            process = b.start();
        }

        private synchronized void pause(long ms) {
            long end = SystemClock.elapsedRealtime() + ms;
            try {
                for (long left = ms; !quitting && left > 0; left = end - SystemClock.elapsedRealtime()) wait(left);
            } catch (InterruptedException e) {
                quitting = true;
            }
        }

        private synchronized void now(Phase s) {
            if (!quitting) phase = s;
        }

        /** Один запуск до самого конца. Возвращает, вышел ли сервер по просьбе. */
        private boolean once(File dir) {
            String last = "";
            try {
                port = savedPort(ServerService.this);
                now(Phase.STARTING);
                begin(dir);
                Process p = process;
                if (p == null) return true;
                Runnable quiet = () -> {
                    if (phase == Phase.STARTING) now(Phase.ON);
                };
                main.postDelayed(quiet, QUIET);
                try (BufferedReader r = new BufferedReader(new InputStreamReader(p.getInputStream(), StandardCharsets.UTF_8))) {
                    for (String line; (line = r.readLine()) != null; ) {
                        Log.i(TAG, line);
                        if (!line.trim().isEmpty()) last = line.trim();
                        Matcher m = LISTENS.matcher(line);
                        if (m.find()) {
                            port = Integer.parseInt(m.group(1));
                            now(Phase.ON);
                        }
                    }
                } catch (IOException e) {
                    // destroy() сразу закрывает вывод, а сервер ещё дописывает свои файлы: ждём его ниже.
                    if (!quitting) throw e;
                } finally {
                    main.removeCallbacks(quiet);
                }
                if (p.waitFor() == 0) return true;
            } catch (IOException e) {
                Log.e(TAG, "запуск", e);
                last = String.valueOf(e.getMessage());
            } catch (InterruptedException e) {
                return true;
            }
            trouble = last.replaceFirst("^\\d{4}-\\d\\d-\\d\\d \\S+ \\S+ ", ""); // без даты и времени из журнала
            // Самая частая причина: на телевизоре уже стоит другой сервер.
            if (last.contains("не открыт") && !Port.free(port)) trouble = busy(ServerService.this, port);
            now(Phase.FAILED);
            return false;
        }

        @Override
        public void run() {
            File dir = dir(ServerService.this);
            for (long pause = PAUSE; !quitting; pause = Math.min(pause * 2, PAUSE_MAX)) {
                long from = SystemClock.elapsedRealtime();
                if (once(dir)) break;
                // Проработал долго — это новая беда, а не прежняя.
                if (SystemClock.elapsedRealtime() - from > PAUSE_MAX) pause = PAUSE;
                pause(pause);
            }
            // Попросили не отсюда, а по адресу /shutdown: сейчас не поднимаем, но автозапуск остаётся — его выключает только кнопка.
            main.post(ServerService.this::ended);
        }
    }
}
