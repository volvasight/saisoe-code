package id.volvasight.saisoecode;

import android.app.Notification;
import android.app.NotificationChannel;
import android.app.NotificationManager;
import android.app.PendingIntent;
import android.app.Service;
import android.content.Context;
import android.content.Intent;
import android.graphics.drawable.Icon;
import android.net.ConnectivityManager;
import android.os.Build;
import android.os.Handler;
import android.os.IBinder;
import android.os.Looper;
import android.os.PowerManager;
import android.system.Os;
import android.util.Log;

import org.json.JSONObject;

import java.io.BufferedReader;
import java.io.File;
import java.io.FileReader;
import java.io.FileWriter;
import java.io.InputStreamReader;
import java.io.OutputStream;
import java.net.HttpURLConnection;
import java.net.URL;
import java.net.URLEncoder;
import java.nio.charset.StandardCharsets;
import java.security.SecureRandom;
import java.util.Map;

/**
 * Foreground Android service supervising the native ARM64 Bionic saisoe-daemon process.
 */
public class SaisoeService extends Service {
    public static final int DAEMON_PORT = 45207;
    public static final String DAEMON_HOST = "127.0.0.1";
    public static final String ACTION_RESOLVE_APPROVAL = "id.volvasight.saisoecode.ACTION_RESOLVE_APPROVAL";
    public static final String EXTRA_APPROVAL_ID = "approval_id";
    public static final String EXTRA_APPROVED = "approved";
    public static final String EXTRA_NOTIF_ID = "notif_id";

    private static final String TAG = "SaisoeService";
    private static final String CHANNEL_DAEMON = "saisoe_daemon";
    private static final String CHANNEL_ATTENTION = "saisoe_attention";
    private static final String IPC_PREFIX = "__SAISOE_IPC__ ";
    private static final int NOTIF_ID_DAEMON = 1001;
    private static final int NOTIF_ID_ATTENTION = 1002;
    private static final int MAX_RESTARTS = 3;
    private static final long HEALTHY_UPTIME_RESET_MS = 60_000L;
    private static final long IDLE_WAKELOCK_RELEASE_MS = 30_000L;
    private static final long WAKELOCK_TIMEOUT_MS = 30L * 60L * 1000L;

    private volatile boolean running = false;
    private Process daemonProcess;
    private PowerManager.WakeLock wakeLock;
    private Thread supervisorThread;
    private ConnectivityManager.NetworkCallback networkCallback;
    private final Handler mainHandler = new Handler(Looper.getMainLooper());
    private final Runnable releaseWakeLockRunnable = () -> {
        if (wakeLock != null && wakeLock.isHeld()) {
            wakeLock.release();
        }
        updateNotification("Idle on 127.0.0.1:" + DAEMON_PORT);
    };

    public static File tokenFile(Context ctx) {
        return new File(RuntimeInstaller.dataDir(ctx), ".host_token");
    }

    public static synchronized String readOrCreateToken(Context ctx) {
        File tf = tokenFile(ctx);
        File parent = tf.getParentFile();
        if (parent != null && !parent.exists()) {
            parent.mkdirs();
        }
        if (tf.exists()) {
            try (BufferedReader br = new BufferedReader(new FileReader(tf))) {
                String line = br.readLine();
                if (line != null && line.trim().length() >= 32) {
                    return line.trim();
                }
            } catch (Exception ignored) {
            }
        }
        byte[] rnd = new byte[32];
        new SecureRandom().nextBytes(rnd);
        StringBuilder sb = new StringBuilder(64);
        for (byte b : rnd) {
            sb.append(String.format("%02x", b));
        }
        String token = sb.toString();
        try (FileWriter fw = new FileWriter(tf)) {
            fw.write(token);
        } catch (Exception e) {
            Log.e(TAG, "Failed writing host token", e);
        }
        try {
            Os.chmod(tf.getAbsolutePath(), 0600);
        } catch (Exception ignored) {
        }
        return token;
    }

    @Override
    public void onCreate() {
        super.onCreate();
        createChannels();
        NetworkConfigWriter.write(this);
        networkCallback = NetworkConfigWriter.registerCallback(this);
        startForeground(NOTIF_ID_DAEMON, buildDaemonNotification("Starting Saisoe engine…"));
        PowerManager pm = (PowerManager) getSystemService(POWER_SERVICE);
        if (pm != null) {
            wakeLock = pm.newWakeLock(PowerManager.PARTIAL_WAKE_LOCK, "saisoe:daemon");
            wakeLock.setReferenceCounted(false);
        }
        running = true;
        supervisorThread = new Thread(this::superviseDaemon, "saisoe-daemon-supervisor");
        supervisorThread.start();
    }

    @Override
    public int onStartCommand(Intent intent, int flags, int startId) {
        if (intent != null && ACTION_RESOLVE_APPROVAL.equals(intent.getAction())) {
            final String approvalId = intent.getStringExtra(EXTRA_APPROVAL_ID);
            final boolean approved = intent.getBooleanExtra(EXTRA_APPROVED, false);
            final int notifId = intent.getIntExtra(EXTRA_NOTIF_ID, -1);
            if (isSafeId(approvalId)) {
                final String token = readOrCreateToken(this);
                new Thread(() -> resolveApprovalHttp(token, approvalId, approved), "saisoe-notif-resolve").start();
            }
            if (notifId >= 0) {
                NotificationManager nm = (NotificationManager) getSystemService(NOTIFICATION_SERVICE);
                if (nm != null) {
                    nm.cancel(notifId);
                }
            }
        }
        return START_STICKY;
    }

    @Override
    public void onDestroy() {
        running = false;
        mainHandler.removeCallbacksAndMessages(null);
        NetworkConfigWriter.unregisterCallback(this, networkCallback);
        networkCallback = null;
        if (daemonProcess != null) {
            daemonProcess.destroy();
            daemonProcess = null;
        }
        if (wakeLock != null && wakeLock.isHeld()) {
            wakeLock.release();
        }
        super.onDestroy();
    }

    @Override
    public IBinder onBind(Intent intent) {
        return null;
    }

    private void setDaemonActive(boolean active, int activeWorkers, int activePtys) {
        mainHandler.post(() -> {
            if (!running) return;
            if (active) {
                mainHandler.removeCallbacks(releaseWakeLockRunnable);
                if (wakeLock != null && !wakeLock.isHeld()) {
                    wakeLock.acquire(WAKELOCK_TIMEOUT_MS);
                }
                updateNotification("Active · " + activeWorkers + " agent, " + activePtys + " PTY");
            } else {
                mainHandler.removeCallbacks(releaseWakeLockRunnable);
                mainHandler.postDelayed(releaseWakeLockRunnable, IDLE_WAKELOCK_RELEASE_MS);
            }
        });
    }

    private void releaseWakeLockNow() {
        mainHandler.post(() -> {
            mainHandler.removeCallbacks(releaseWakeLockRunnable);
            if (wakeLock != null && wakeLock.isHeld()) {
                wakeLock.release();
            }
        });
    }

    private void handleDaemonIpc(String jsonLine) {
        try {
            JSONObject obj = new JSONObject(jsonLine);
            String type = obj.optString("type", "");
            switch (type) {
                case "activity": {
                    boolean working = obj.optBoolean("working", false);
                    int workers = obj.optInt("active_workers", 0);
                    int ptys = obj.optInt("active_ptys", 0);
                    setDaemonActive(working, workers, ptys);
                    break;
                }
                case "approval": {
                    String id = obj.optString("id", "");
                    String toolName = obj.optString("tool_name", "tool");
                    String summary = obj.optString("summary", "Agent requests permission");
                    if (isSafeId(id) && !MainActivity.isForeground()) {
                        showApprovalNotification(id, toolName, summary);
                    }
                    break;
                }
                case "approval_resolved": {
                    String id = obj.optString("id", "");
                    if (!id.isEmpty()) {
                        NotificationManager nm = (NotificationManager) getSystemService(NOTIFICATION_SERVICE);
                        if (nm != null) {
                            nm.cancel(approvalNotifId(id));
                        }
                    }
                    break;
                }
                case "browser_command": {
                    Intent browser = new Intent(this, BrowserActivity.class);
                    browser.addFlags(Intent.FLAG_ACTIVITY_NEW_TASK);
                    try {
                        startActivity(browser);
                    } catch (Exception e) {
                        Log.w(TAG, "Could not open agent browser", e);
                    }
                    break;
                }
                case "session_attention": {
                    if (!MainActivity.isForeground()) {
                        String title = obj.optString("title", "Saisoe session");
                        String status = obj.optString("status", "done");
                        showAttentionNotification(this, title, "Session " + status);
                    }
                    break;
                }
                default:
                    break;
            }
        } catch (Exception e) {
            Log.w(TAG, "Malformed daemon IPC payload", e);
        }
    }

    private void superviseDaemon() {
        try {
            RuntimeInstaller.ensureInstalled(this);
        } catch (Exception e) {
            Log.e(TAG, "Runtime install failed", e);
            return;
        }

        File daemonBin = new File(getApplicationInfo().nativeLibraryDir, "libsaisoe_daemon.so");
        File dataDir = RuntimeInstaller.dataDir(this);
        File prefixDir = RuntimeInstaller.prefixDir(this);
        File webDir = RuntimeInstaller.webDir(this);
        File tokFile = tokenFile(this);
        readOrCreateToken(this);
        SecretVault vault = new SecretVault(this);

        int restarts = 0;
        while (running && restarts <= MAX_RESTARTS) {
            long startedAt = System.currentTimeMillis();
            try {
                ProcessBuilder pb = new ProcessBuilder(
                        daemonBin.getAbsolutePath(),
                        "--host", DAEMON_HOST,
                        "--port", String.valueOf(DAEMON_PORT),
                        "--data-dir", dataDir.getAbsolutePath(),
                        "--prefix-dir", prefixDir.getAbsolutePath(),
                        "--web-dir", webDir.getAbsolutePath(),
                        "--token-file", tokFile.getAbsolutePath(),
                        "--pkg-id", getPackageName()
                );
                Map<String, String> env = pb.environment();
                File homeDir = new File(prefixDir, "home");
                File tmpDir = new File(prefixDir, "tmp");
                env.put("PREFIX", prefixDir.getAbsolutePath());
                env.put("HOME", homeDir.getAbsolutePath());
                env.put("TMPDIR", tmpDir.getAbsolutePath());
                env.put("CLAUDE_CODE_TMPDIR", tmpDir.getAbsolutePath());
                env.put("PATH", new File(prefixDir, "bin").getAbsolutePath() + ":" + System.getenv("PATH"));
                env.put("LD_LIBRARY_PATH", new File(prefixDir, "lib").getAbsolutePath());
                env.put("XDG_CONFIG_HOME", new File(homeDir, ".config").getAbsolutePath());
                env.put("XDG_DATA_HOME", new File(homeDir, ".local/share").getAbsolutePath());
                env.put("XDG_CACHE_HOME", new File(homeDir, ".cache").getAbsolutePath());
                File certFile = new File(prefixDir, "etc/tls/cert.pem");
                if (certFile.exists()) {
                    env.put("SSL_CERT_FILE", certFile.getAbsolutePath());
                    env.put("NODE_EXTRA_CA_CERTS", certFile.getAbsolutePath());
                }
                File openUrlBin = new File(prefixDir, "bin/saisoe-open-url");
                File xdgOpen = new File(prefixDir, "bin/xdg-open");
                if (openUrlBin.exists()) {
                    env.put("BROWSER", openUrlBin.getAbsolutePath());
                } else if (xdgOpen.exists()) {
                    env.put("BROWSER", xdgOpen.getAbsolutePath());
                }
                env.put("SAISOE_PKG_ID", getPackageName());
                env.put("SAISOE_ANDROID_IPC", "1");
                for (Map.Entry<String, String> s : vault.loadAll().entrySet()) {
                    if (s.getValue() != null && !s.getValue().isEmpty()) {
                        env.put(s.getKey(), s.getValue());
                    }
                }
                pb.redirectErrorStream(true);
                daemonProcess = pb.start();
                startedAt = System.currentTimeMillis();
                updateNotification("Idle on 127.0.0.1:" + DAEMON_PORT);

                try (BufferedReader br = new BufferedReader(
                        new InputStreamReader(daemonProcess.getInputStream()))) {
                    String line;
                    while ((line = br.readLine()) != null) {
                        if (line.startsWith(IPC_PREFIX)) {
                            handleDaemonIpc(line.substring(IPC_PREFIX.length()));
                        } else {
                            Log.i("saisoe-daemon", line);
                        }
                    }
                }
                int code = daemonProcess.waitFor();
                Log.w(TAG, "saisoe-daemon exited with code " + code);
            } catch (Exception e) {
                Log.e(TAG, "Failed launching saisoe-daemon", e);
            } finally {
                releaseWakeLockNow();
            }
            if (!running) break;
            if (System.currentTimeMillis() - startedAt > HEALTHY_UPTIME_RESET_MS) {
                restarts = 0;
            } else {
                restarts++;
            }
            long delayMs = Math.min(1500L * (1L << Math.min(restarts, 3)), 10_000L);
            try {
                Thread.sleep(delayMs);
            } catch (InterruptedException ignored) {
                break;
            }
        }
    }

    private void resolveApprovalHttp(String token, String approvalId, boolean approved) {
        HttpURLConnection conn = null;
        try {
            String encoded = URLEncoder.encode(approvalId, "UTF-8");
            URL url = new URL("http://" + DAEMON_HOST + ":" + DAEMON_PORT + "/api/approvals/" + encoded + "/resolve");
            conn = (HttpURLConnection) url.openConnection();
            conn.setRequestMethod("POST");
            conn.setConnectTimeout(3000);
            conn.setReadTimeout(3000);
            conn.setDoOutput(true);
            conn.setRequestProperty("Authorization", "Bearer " + token);
            conn.setRequestProperty("Content-Type", "application/json");
            byte[] payload = ("{\"approved\":" + approved + "}").getBytes(StandardCharsets.UTF_8);
            try (OutputStream os = conn.getOutputStream()) {
                os.write(payload);
            }
            conn.getResponseCode();
        } catch (Exception e) {
            Log.w(TAG, "Failed resolving approval from notification", e);
        } finally {
            if (conn != null) conn.disconnect();
        }
    }

    private static boolean isSafeId(String id) {
        if (id == null || id.isEmpty() || id.length() > 128) return false;
        for (int i = 0; i < id.length(); i++) {
            char c = id.charAt(i);
            if (!((c >= 'a' && c <= 'z') || (c >= 'A' && c <= 'Z') || (c >= '0' && c <= '9') || c == '-' || c == '_')) {
                return false;
            }
        }
        return true;
    }

    private static int approvalNotifId(String id) {
        return 2000 + (Math.abs(id.hashCode()) % 50000);
    }

    private static int pendingIntentFlags() {
        int flags = PendingIntent.FLAG_UPDATE_CURRENT;
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.M) {
            flags |= PendingIntent.FLAG_IMMUTABLE;
        }
        return flags;
    }

    private void showApprovalNotification(String approvalId, String toolName, String summary) {
        NotificationManager nm = (NotificationManager) getSystemService(NOTIFICATION_SERVICE);
        if (nm == null) return;
        int notifId = approvalNotifId(approvalId);

        Intent open = new Intent(this, MainActivity.class);
        PendingIntent openPi = PendingIntent.getActivity(this, notifId, open, pendingIntentFlags());

        Intent approveIntent = new Intent(this, SaisoeService.class);
        approveIntent.setAction(ACTION_RESOLVE_APPROVAL);
        approveIntent.putExtra(EXTRA_APPROVAL_ID, approvalId);
        approveIntent.putExtra(EXTRA_APPROVED, true);
        approveIntent.putExtra(EXTRA_NOTIF_ID, notifId);
        PendingIntent approvePi = Build.VERSION.SDK_INT >= Build.VERSION_CODES.O
                ? PendingIntent.getForegroundService(this, notifId * 2, approveIntent, pendingIntentFlags())
                : PendingIntent.getService(this, notifId * 2, approveIntent, pendingIntentFlags());

        Intent denyIntent = new Intent(this, SaisoeService.class);
        denyIntent.setAction(ACTION_RESOLVE_APPROVAL);
        denyIntent.putExtra(EXTRA_APPROVAL_ID, approvalId);
        denyIntent.putExtra(EXTRA_APPROVED, false);
        denyIntent.putExtra(EXTRA_NOTIF_ID, notifId);
        PendingIntent denyPi = Build.VERSION.SDK_INT >= Build.VERSION_CODES.O
                ? PendingIntent.getForegroundService(this, notifId * 2 + 1, denyIntent, pendingIntentFlags())
                : PendingIntent.getService(this, notifId * 2 + 1, denyIntent, pendingIntentFlags());

        Notification.Action approveAction = new Notification.Action.Builder(
                Icon.createWithResource(this, android.R.drawable.ic_input_add),
                "Approve",
                approvePi
        ).build();
        Notification.Action denyAction = new Notification.Action.Builder(
                Icon.createWithResource(this, android.R.drawable.ic_delete),
                "Deny",
                denyPi
        ).build();

        Notification n = new Notification.Builder(this, CHANNEL_ATTENTION)
                .setSmallIcon(android.R.drawable.ic_dialog_info)
                .setContentTitle("Approval needed: " + toolName)
                .setContentText(summary)
                .setContentIntent(openPi)
                .setAutoCancel(true)
                .addAction(approveAction)
                .addAction(denyAction)
                .build();
        nm.notify(notifId, n);
    }

    public static boolean isDaemonHealthy(String token) {
        try {
            URL url = new URL("http://" + DAEMON_HOST + ":" + DAEMON_PORT + "/api/info");
            HttpURLConnection conn = (HttpURLConnection) url.openConnection();
            conn.setConnectTimeout(600);
            conn.setReadTimeout(600);
            conn.setRequestProperty("Authorization", "Bearer " + token);
            int code = conn.getResponseCode();
            conn.disconnect();
            return code == 200;
        } catch (Exception e) {
            return false;
        }
    }

    public static void showAttentionNotification(Context ctx, String title, String body) {
        NotificationManager nm = (NotificationManager) ctx.getSystemService(NOTIFICATION_SERVICE);
        if (nm == null) return;
        Intent open = new Intent(ctx, MainActivity.class);
        PendingIntent pi = PendingIntent.getActivity(ctx, 0, open, pendingIntentFlags());
        Notification n = new Notification.Builder(ctx, CHANNEL_ATTENTION)
                .setSmallIcon(android.R.drawable.ic_dialog_info)
                .setContentTitle(title)
                .setContentText(body)
                .setContentIntent(pi)
                .setAutoCancel(true)
                .build();
        nm.notify(NOTIF_ID_ATTENTION, n);
    }

    public static void cancelAttentionNotification(Context ctx) {
        NotificationManager nm = (NotificationManager) ctx.getSystemService(NOTIFICATION_SERVICE);
        if (nm != null) {
            nm.cancel(NOTIF_ID_ATTENTION);
        }
    }

    private void createChannels() {
        NotificationManager nm = (NotificationManager) getSystemService(NOTIFICATION_SERVICE);
        if (nm == null) return;
        NotificationChannel chDaemon = new NotificationChannel(
                CHANNEL_DAEMON,
                getString(R.string.notif_channel_daemon),
                NotificationManager.IMPORTANCE_LOW
        );
        NotificationChannel chAttention = new NotificationChannel(
                CHANNEL_ATTENTION,
                getString(R.string.notif_channel_attention),
                NotificationManager.IMPORTANCE_DEFAULT
        );
        nm.createNotificationChannel(chDaemon);
        nm.createNotificationChannel(chAttention);
    }

    private void updateNotification(String text) {
        NotificationManager nm = (NotificationManager) getSystemService(NOTIFICATION_SERVICE);
        if (nm != null) {
            nm.notify(NOTIF_ID_DAEMON, buildDaemonNotification(text));
        }
    }

    private Notification buildDaemonNotification(String text) {
        Intent open = new Intent(this, MainActivity.class);
        PendingIntent pi = PendingIntent.getActivity(this, 0, open, pendingIntentFlags());
        Notification.Builder b = Build.VERSION.SDK_INT >= Build.VERSION_CODES.O
                ? new Notification.Builder(this, CHANNEL_DAEMON)
                : new Notification.Builder(this);
        return b.setSmallIcon(android.R.drawable.stat_notify_sync_noanim)
                .setContentTitle(getString(R.string.app_name))
                .setContentText(text)
                .setContentIntent(pi)
                .setOngoing(true)
                .build();
    }
}
