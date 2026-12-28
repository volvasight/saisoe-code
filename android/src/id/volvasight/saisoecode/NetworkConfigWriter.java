package id.volvasight.saisoecode;

import android.content.Context;
import android.net.ConnectivityManager;
import android.net.LinkProperties;
import android.net.Network;
import android.util.Log;

import java.io.File;
import java.io.FileOutputStream;
import java.net.InetAddress;
import java.nio.charset.StandardCharsets;
import java.util.LinkedHashSet;
import java.util.List;
import java.util.Set;

/**
 * Materializes DNS configuration atomically into $PREFIX/etc and $PREFIX/glibc/etc
 * so native Termux glibc (ld-linux-aarch64.so.1 / libc.so.6) resolves DNS natively
 * for pure native glibc on Android.
 */
public final class NetworkConfigWriter {
    private static final String TAG = "SaisoeNetConfig";

    private NetworkConfigWriter() {}

    public static void write(Context ctx) {
        Set<String> servers = new LinkedHashSet<>();
        try {
            ConnectivityManager cm = (ConnectivityManager) ctx.getSystemService(Context.CONNECTIVITY_SERVICE);
            if (cm != null) {
                Network active = cm.getActiveNetwork();
                if (active != null) {
                    LinkProperties lp = cm.getLinkProperties(active);
                    if (lp != null) {
                        List<InetAddress> dnsList = lp.getDnsServers();
                        if (dnsList != null) {
                            for (InetAddress addr : dnsList) {
                                if (addr == null) continue;
                                String ip = addr.getHostAddress();
                                if (ip != null && !ip.trim().isEmpty()) {
                                    servers.add(ip.trim());
                                }
                            }
                        }
                    }
                }
            }
        } catch (Exception e) {
            Log.w(TAG, "DNS collection warning: " + e.getMessage());
        }

        servers.add("1.1.1.1");
        servers.add("8.8.8.8");

        StringBuilder resolv = new StringBuilder();
        for (String ip : servers) {
            resolv.append("nameserver ").append(ip).append('\n');
        }
        String resolvTxt = resolv.toString();
        String hostsTxt = "127.0.0.1 localhost\n::1 ip6-localhost\n";
        String nssTxt = "hosts: files dns\n";

        File prefix = RuntimeInstaller.prefixDir(ctx);
        writeEtcDir(new File(prefix, "etc"), resolvTxt, hostsTxt, nssTxt);
        writeEtcDir(new File(prefix, "glibc/etc"), resolvTxt, hostsTxt, nssTxt);
    }

    public static ConnectivityManager.NetworkCallback registerCallback(final Context ctx) {
        try {
            ConnectivityManager cm = (ConnectivityManager) ctx.getSystemService(Context.CONNECTIVITY_SERVICE);
            if (cm == null) return null;
            final Context appCtx = ctx.getApplicationContext();
            ConnectivityManager.NetworkCallback cb = new ConnectivityManager.NetworkCallback() {
                @Override
                public void onAvailable(Network network) {
                    write(appCtx);
                }

                @Override
                public void onLinkPropertiesChanged(Network network, LinkProperties linkProperties) {
                    write(appCtx);
                }

                @Override
                public void onLost(Network network) {
                    write(appCtx);
                }
            };
            cm.registerDefaultNetworkCallback(cb);
            return cb;
        } catch (Exception e) {
            Log.w(TAG, "Failed registering network callback: " + e.getMessage());
            return null;
        }
    }

    public static void unregisterCallback(Context ctx, ConnectivityManager.NetworkCallback cb) {
        if (cb == null) return;
        try {
            ConnectivityManager cm = (ConnectivityManager) ctx.getSystemService(Context.CONNECTIVITY_SERVICE);
            if (cm != null) {
                cm.unregisterNetworkCallback(cb);
            }
        } catch (Exception e) {
            Log.w(TAG, "Failed unregistering network callback: " + e.getMessage());
        }
    }

    private static void writeEtcDir(File dir, String resolvTxt, String hostsTxt, String nssTxt) {
        try {
            if (!dir.exists() && !dir.mkdirs()) {
                Log.w(TAG, "Could not create dir: " + dir);
                return;
            }
            writeAtomic(new File(dir, "resolv.conf"), resolvTxt);
            writeAtomic(new File(dir, "hosts"), hostsTxt);
            writeAtomic(new File(dir, "nsswitch.conf"), nssTxt);
        } catch (Exception e) {
            Log.w(TAG, "Failed writing DNS files in " + dir + ": " + e.getMessage());
        }
    }

    private static void writeAtomic(File target, String content) throws Exception {
        File tmp = new File(target.getParentFile(), target.getName() + ".tmp");
        try (FileOutputStream fos = new FileOutputStream(tmp)) {
            fos.write(content.getBytes(StandardCharsets.UTF_8));
            fos.flush();
        }
        if (!tmp.renameTo(target)) {
            if (target.exists()) {
                target.delete();
            }
            if (!tmp.renameTo(target)) {
                try (FileOutputStream fos = new FileOutputStream(target)) {
                    fos.write(content.getBytes(StandardCharsets.UTF_8));
                    fos.flush();
                }
                tmp.delete();
            }
        }
    }
}
