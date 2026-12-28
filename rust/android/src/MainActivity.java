package io.github.rustynail1355.torrserver;

import android.Manifest;
import android.app.Activity;
import android.content.pm.PackageManager;
import android.content.res.Configuration;
import android.os.Build;
import android.os.Bundle;
import android.os.Handler;
import android.os.Looper;
import android.os.SystemClock;
import android.text.TextUtils;
import android.view.View;
import android.widget.Button;
import android.widget.EditText;
import android.widget.TextView;
import java.io.IOException;
import java.net.Inet4Address;
import java.net.InetAddress;
import java.net.NetworkInterface;
import java.net.SocketException;
import java.util.Collections;
import java.util.Set;
import java.util.TreeSet;

/** Единственный экран: что с сервером, по какому адресу страница, две кнопки. */
public final class MainActivity extends Activity {
    private final Handler main = new Handler(Looper.getMainLooper());
    private TextView status, address, hint;
    private Button start, stop;
    private EditText port;
    private TextView portHint;
    /** Порт, который поле показывало последним: пока человек его не правил, поле следует за сервером. */
    private String shown = "";
    private long pressed = -1000;

    @Override
    protected void onCreate(Bundle saved) {
        super.onCreate(saved);
        setContentView(R.layout.main);
        status = findViewById(R.id.status);
        address = findViewById(R.id.address);
        hint = findViewById(R.id.hint);
        start = findViewById(R.id.start);
        stop = findViewById(R.id.stop);
        start.setOnClickListener(v -> press(true));
        stop.setOnClickListener(v -> press(false));
        port = findViewById(R.id.port);
        portHint = findViewById(R.id.port_hint);
        findViewById(R.id.save).setOnClickListener(v -> save());
        port.setOnEditorActionListener((v, action, key) -> {
            save();
            return false; // клавиатуру система уберёт сама
        });
        portNow(ServerService.savedPort(this));
        // Первый раз запускаем сами; дальше — если не остановили кнопкой.
        boolean first = !getSharedPreferences("app", MODE_PRIVATE).contains("on");
        if (first || ServerService.wanted(this)) ServerService.start(this);
        // На телевизоре уведомлений не видно, спрашивать о них незачем.
        boolean tv = (getResources().getConfiguration().uiMode & Configuration.UI_MODE_TYPE_MASK) == Configuration.UI_MODE_TYPE_TELEVISION;
        String ask = Manifest.permission.POST_NOTIFICATIONS;
        if (first && !tv && Build.VERSION.SDK_INT >= 33 && checkSelfPermission(ask) != PackageManager.PERMISSION_GRANTED) requestPermissions(new String[] {ask}, 0);
    }

    @Override
    protected void onResume() {
        super.onResume();
        tick();
    }

    @Override
    protected void onPause() {
        super.onPause();
        main.removeCallbacksAndMessages(null);
    }

    private void press(boolean on) {
        // После нажатия выделение уходит на соседнюю кнопку: двойное OK на пульте отменило бы само себя.
        if (SystemClock.elapsedRealtime() - pressed < 1000) return;
        pressed = SystemClock.elapsedRealtime();
        if (on) ServerService.start(this);
        else ServerService.stop(this);
        main.removeCallbacksAndMessages(null);
        main.postDelayed(this::tick, 200);
    }

    private void tick() {
        show();
        main.postDelayed(this::tick, 1000);
    }

    private void show() {
        ServerService.Phase s = ServerService.phase;
        boolean on = s == ServerService.Phase.ON;
        int text = R.string.off;
        if (on) text = R.string.on;
        else if (s == ServerService.Phase.STARTING) text = R.string.starting;
        else if (s == ServerService.Phase.STOPPING) text = R.string.stopping;
        else if (s == ServerService.Phase.FAILED) text = R.string.failed;
        status.setText(text);
        String at = on ? addresses(ServerService.port) : "";
        address.setText(on && at.isEmpty() ? getString(R.string.no_network) : at);
        address.setVisibility(on ? View.VISIBLE : View.GONE);
        if (on) hint.setText(at.isEmpty() ? "" : getString(R.string.hint_on));
        else if (s == ServerService.Phase.FAILED) hint.setText(ServerService.trouble);
        else if (s == ServerService.Phase.OFF) hint.setText(ServerService.wanted(this) ? R.string.hint_later : R.string.hint_off);
        else hint.setText("");
        if (on) portNow(ServerService.port);
        boolean idle = s == ServerService.Phase.OFF || s == ServerService.Phase.STOPPING;
        enable(start, stop, idle);
    }

    /** Выключенная кнопка теряет выделение, и пульт остался бы без него: переводим на соседнюю. С поля порта не уводим. */
    private void enable(Button start, Button stop, boolean idle) {
        Button use = idle ? start : stop, other = idle ? stop : start;
        use.setEnabled(true);
        if (other.isFocused() || getCurrentFocus() == null) use.requestFocus();
        other.setEnabled(false);
    }

    private void portNow(int now) {
        String text = String.valueOf(now);
        if (text.equals(shown)) return;
        if (port.getText().toString().equals(shown)) port.setText(text);
        shown = text;
    }

    private void save() {
        int want;
        try {
            want = Integer.parseInt(port.getText().toString().trim());
        } catch (NumberFormatException e) {
            want = 0;
        }
        if (want < Port.MIN || want > Port.MAX) {
            portHint.setText(getString(R.string.port_range, Port.MIN, Port.MAX));
            return;
        }
        ServerService.Phase now = ServerService.phase;
        // Порт сейчас держит наш же сервер: проверка назвала бы его чужим.
        if (now == ServerService.Phase.STARTING || now == ServerService.Phase.STOPPING || SystemClock.elapsedRealtime() - pressed < 1000) {
            portHint.setText(R.string.port_wait);
            return;
        }
        boolean on = now == ServerService.Phase.ON;
        // На странице порт могли сменить, а сервер не перезапустить: тогда дело ещё не сделано.
        if (want == ServerService.savedPort(this) && (on ? want == ServerService.port : !ServerService.wanted(this))) {
            portHint.setText(R.string.port_same);
            return;
        }
        // Свой же работающий сервер портом не мешает: он его и занимает.
        if (!(on && want == ServerService.port) && !Port.free(want)) {
            portHint.setText(ServerService.busy(this, want));
            return;
        }
        try {
            ServerService.setPort(this, want);
        } catch (IOException e) {
            portHint.setText(R.string.port_not_saved);
            return;
        }
        shown = String.valueOf(want);
        pressed = SystemClock.elapsedRealtime();
        main.removeCallbacksAndMessages(null);
        main.postDelayed(this::tick, 500);
        portHint.setText(getString(ServerService.wanted(this) ? R.string.port_restart : R.string.port_saved, want));
    }

    private static String addresses(int port) {
        Set<String> all = new TreeSet<>();
        try {
            for (NetworkInterface n : Collections.list(NetworkInterface.getNetworkInterfaces())) {
                if (!n.isUp() || n.isLoopback() || n.isPointToPoint()) continue; // последнее — VPN и мобильная связь
                for (InetAddress a : Collections.list(n.getInetAddresses()))
                    if (a instanceof Inet4Address && !a.isLinkLocalAddress()) all.add("http://" + a.getHostAddress() + ":" + port);
            }
        } catch (SocketException | NullPointerException e) {
            return ""; // сети нет
        }
        return TextUtils.join("\n", all);
    }
}
