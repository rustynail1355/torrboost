package io.github.rustynail1355.torrserver;

import android.content.BroadcastReceiver;
import android.content.Context;
import android.content.Intent;

/** Телевизор включился или приложение обновили: сервер поднимаем, если его не останавливали кнопкой. */
public final class BootReceiver extends BroadcastReceiver {
    @Override
    public void onReceive(Context c, Intent i) {
        String what = i.getAction();
        boolean ours = Intent.ACTION_BOOT_COMPLETED.equals(what) || Intent.ACTION_MY_PACKAGE_REPLACED.equals(what);
        if (ours && ServerService.wanted(c)) ServerService.start(c);
    }
}
