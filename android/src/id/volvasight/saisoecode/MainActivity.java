package id.volvasight.saisoecode;

import android.annotation.SuppressLint;
import android.app.Activity;
import android.content.ActivityNotFoundException;
import android.content.ClipData;
import android.content.Intent;
import android.content.SharedPreferences;
import android.graphics.Color;
import android.net.Uri;
import android.os.Build;
import android.os.Bundle;
import android.os.Handler;
import android.os.Looper;
import android.provider.Settings;
import android.speech.RecognizerIntent;
import android.view.View;
import android.view.Window;
import android.webkit.JavascriptInterface;
import android.webkit.ValueCallback;
import android.webkit.WebChromeClient;
import android.webkit.WebResourceRequest;
import android.webkit.WebSettings;
import android.webkit.WebView;
import android.webkit.WebViewClient;

import java.security.SecureRandom;
import java.util.ArrayList;
import java.util.Locale;

/**
 * Thin native Android WebView shell hosting the SaIsoE Code local workbench.
 */
public class MainActivity extends Activity {
    private static final int REQ_PICK_FOLDER = 2001;
    private static final int REQ_INSTALL_UNKNOWN_APPS = 2002;
    private static final int REQ_FILE_CHOOSER = 2003;
    private static final int REQ_VOICE_DICTATION = 2004;
    private static final String PREFS_UI = "saisoe_ui_prefs";
    private static final String KEY_THEME = "resolved_theme";
    private static final String LOOPBACK_ORIGIN = "http://" + SaisoeService.DAEMON_HOST + ":" + SaisoeService.DAEMON_PORT;

    private static volatile boolean foreground = false;

    private WebView webView;
    private SecretVault vault;
    private String hostToken;
    private String capToken;
    private String pendingApkFileName;
    private ValueCallback<Uri[]> filePathCallback;
    private final Handler handler = new Handler(Looper.getMainLooper());

    public static boolean isForeground() {
        return foreground;
    }

    @SuppressLint("SetJavaScriptEnabled")
    @Override
    protected void onCreate(Bundle savedInstanceState) {
        super.onCreate(savedInstanceState);
        vault = new SecretVault(this);
        hostToken = SaisoeService.readOrCreateToken(this);
        capToken = generateCapToken();

        // Start the foreground Rust daemon service.
        Intent svc = new Intent(this, SaisoeService.class);
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.O) {
            startForegroundService(svc);
        } else {
            startService(svc);
        }

        webView = new WebView(this);
        SharedPreferences prefs = getSharedPreferences(PREFS_UI, MODE_PRIVATE);
        String savedTheme = prefs.getString(KEY_THEME, "dark");
        applySystemTheme(savedTheme);
        WebSettings ws = webView.getSettings();
        ws.setJavaScriptEnabled(true);
        ws.setDomStorageEnabled(true);
        ws.setAllowFileAccess(false);
        ws.setAllowContentAccess(false);
        ws.setDatabaseEnabled(true);
        ws.setMediaPlaybackRequiresUserGesture(false);

        webView.addJavascriptInterface(new HostBridge(), "SaisoeHost");
        webView.setWebChromeClient(new WebChromeClient() {
            @Override
            public boolean onShowFileChooser(
                    WebView view,
                    ValueCallback<Uri[]> callback,
                    FileChooserParams params
            ) {
                if (filePathCallback != null) {
                    filePathCallback.onReceiveValue(null);
                    filePathCallback = null;
                }
                filePathCallback = callback;
                Intent intent;
                try {
                    intent = params.createIntent();
                } catch (Exception e) {
                    intent = new Intent(Intent.ACTION_GET_CONTENT);
                    intent.addCategory(Intent.CATEGORY_OPENABLE);
                    intent.setType("image/*");
                }
                try {
                    startActivityForResult(intent, REQ_FILE_CHOOSER);
                    return true;
                } catch (ActivityNotFoundException e) {
                    if (filePathCallback != null) {
                        filePathCallback.onReceiveValue(null);
                        filePathCallback = null;
                    }
                    return false;
                }
            }
        });
        webView.setWebViewClient(new WebViewClient() {
            @Override
            public boolean shouldOverrideUrlLoading(WebView view, WebResourceRequest request) {
                if (!request.isForMainFrame()) {
                    return false;
                }
                Uri uri = request.getUrl();
                if (uri != null && SaisoeService.DAEMON_HOST.equals(uri.getHost())) {
                    return false;
                }
                if (uri != null) {
                    openExternal(uri.toString());
                }
                return true;
            }

            @Override
            public void onPageFinished(WebView view, String url) {
                if (url != null && url.startsWith(LOOPBACK_ORIGIN)) {
                    String js = "window.__SAISOE_TOKEN__=" + quoteJs(hostToken)
                            + ";window.__SAISOE_CAP__=" + quoteJs(capToken)
                            + ";if(window.history&&window.location.search.indexOf('token=')!==-1){"
                            + "window.history.replaceState({},'',window.location.pathname);}"
                            + ";fetch('/api/auth/session',{method:'POST',headers:{'Content-Type':'application/json'},"
                            + "body:JSON.stringify({token:" + quoteJs(hostToken) + "})}).finally(function(){"
                            + "window.dispatchEvent(new CustomEvent('saisoe:host-resume'));});";
                    view.evaluateJavascript(js, null);
                }
            }
        });

        setContentView(webView);
        waitForDaemonAndLoad(0);
    }

    private void waitForDaemonAndLoad(int attempt) {
        new Thread(() -> {
            boolean ok = SaisoeService.isDaemonHealthy(hostToken);
            if (ok || attempt >= 30) {
                handler.post(() -> webView.loadUrl(LOOPBACK_ORIGIN + "/?token=" + Uri.encode(hostToken)));
            } else {
                handler.postDelayed(() -> waitForDaemonAndLoad(attempt + 1), 250);
            }
        }).start();
    }

    @Override
    protected void onResume() {
        super.onResume();
        foreground = true;
        SaisoeService.cancelAttentionNotification(this);
        if (webView != null) {
            webView.onResume();
            webView.evaluateJavascript("window.dispatchEvent(new CustomEvent('saisoe:host-resume'));", null);
        }
    }

    @Override
    protected void onPause() {
        foreground = false;
        super.onPause();
    }

    @Override
    public void onBackPressed() {
        if (webView != null) {
            webView.evaluateJavascript(
                "(function(){try{return typeof window.__saisoeHandleBack==='function'?Boolean(window.__saisoeHandleBack()):false;}catch(e){return false;}})()",
                value -> {
                    if (!"true".equals(value)) {
                        if (webView.canGoBack()) {
                            webView.goBack();
                        } else {
                            moveTaskToBack(true);
                        }
                    }
                }
            );
        } else {
            moveTaskToBack(true);
        }
    }

    @Override
    protected void onActivityResult(int requestCode, int resultCode, Intent data) {
        super.onActivityResult(requestCode, resultCode, data);
        if (requestCode == REQ_PICK_FOLDER && resultCode == RESULT_OK && data != null && data.getData() != null) {
            Uri tree = data.getData();
            String js = "window.dispatchEvent(new CustomEvent('saisoe:folder-picked',{detail:" + quoteJs(tree.toString()) + "}));";
            webView.evaluateJavascript(js, null);
        } else if (requestCode == REQ_INSTALL_UNKNOWN_APPS && pendingApkFileName != null) {
            String targetApk = pendingApkFileName;
            pendingApkFileName = null;
            if (Build.VERSION.SDK_INT < Build.VERSION_CODES.O || getPackageManager().canRequestPackageInstalls()) {
                launchApkInstaller(targetApk);
            }
        } else if (requestCode == REQ_FILE_CHOOSER) {
            if (filePathCallback == null) return;
            Uri[] results = null;
            if (resultCode == RESULT_OK && data != null) {
                ClipData clip = data.getClipData();
                if (clip != null && clip.getItemCount() > 0) {
                    results = new Uri[clip.getItemCount()];
                    for (int i = 0; i < clip.getItemCount(); i++) {
                        results[i] = clip.getItemAt(i).getUri();
                    }
                } else {
                    results = WebChromeClient.FileChooserParams.parseResult(resultCode, data);
                }
            }
            filePathCallback.onReceiveValue(results);
            filePathCallback = null;
        } else if (requestCode == REQ_VOICE_DICTATION && resultCode == RESULT_OK && data != null && webView != null) {
            ArrayList<String> matches = data.getStringArrayListExtra(RecognizerIntent.EXTRA_RESULTS);
            if (matches != null && !matches.isEmpty() && matches.get(0) != null && !matches.get(0).trim().isEmpty()) {
                String js = "window.dispatchEvent(new CustomEvent('saisoe:voice-result',{detail:" + quoteJs(matches.get(0).trim()) + "}));";
                webView.evaluateJavascript(js, null);
            }
        }
    }

    private boolean launchApkInstaller(String fileName) {
        if (ApkFileProvider.resolveSafeApk(this, fileName) == null) {
            return false;
        }
        try {
            Uri apkUri = Uri.parse("content://" + getPackageName() + ".apkprovider/" + Uri.encode(fileName));
            Intent intent = new Intent(Intent.ACTION_VIEW);
            intent.setDataAndType(apkUri, "application/vnd.android.package-archive");
            intent.addFlags(Intent.FLAG_GRANT_READ_URI_PERMISSION | Intent.FLAG_ACTIVITY_NEW_TASK);
            startActivity(intent);
            return true;
        } catch (Exception e) {
            return false;
        }
    }

    private void openExternal(String url) {
        try {
            Intent i = new Intent(Intent.ACTION_VIEW, Uri.parse(url));
            startActivity(i);
        } catch (Exception ignored) {
        }
    }

    private static String generateCapToken() {
        byte[] rnd = new byte[24];
        new SecureRandom().nextBytes(rnd);
        StringBuilder sb = new StringBuilder(48);
        for (byte b : rnd) {
            sb.append(String.format("%02x", b));
        }
        return sb.toString();
    }

    private static String quoteJs(String s) {
        return "\"" + s.replace("\\", "\\\\").replace("\"", "\\\"") + "\"";
    }

    private final class HostBridge {
        private boolean checkCap(String cap) {
            return capToken != null && capToken.equals(cap);
        }

        @JavascriptInterface
        public String getCapabilityToken() {
            return capToken;
        }

        @JavascriptInterface
        public void pickFolder(String cap) {
            if (!checkCap(cap)) return;
            handler.post(() -> {
                Intent i = new Intent(Intent.ACTION_OPEN_DOCUMENT_TREE);
                startActivityForResult(i, REQ_PICK_FOLDER);
            });
        }

        @JavascriptInterface
        public void requestAllFilesAccess(String cap) {
            if (!checkCap(cap)) return;
            handler.post(() -> {
                try {
                    Intent i = new Intent(Settings.ACTION_MANAGE_APP_ALL_FILES_ACCESS_PERMISSION);
                    i.setData(Uri.parse("package:" + getPackageName()));
                    startActivity(i);
                } catch (Exception e) {
                    openExternal("package:" + getPackageName());
                }
            });
        }

        @JavascriptInterface
        public void openExternalUrl(String cap, String url) {
            if (!checkCap(cap) || url == null) return;
            if (url.startsWith("https://") || url.startsWith("http://")) {
                handler.post(() -> openExternal(url));
            }
        }

        @JavascriptInterface
        public boolean saveSecret(String cap, String key, String value) {
            if (!checkCap(cap)) return false;
            return vault.save(key, value);
        }

        @JavascriptInterface
        public boolean deleteSecret(String cap, String key) {
            if (!checkCap(cap)) return false;
            return vault.delete(key);
        }

        @JavascriptInterface
        public void openBrowser(String cap) {
            if (!checkCap(cap)) return;
            handler.post(() -> {
                try {
                    startActivity(new Intent(MainActivity.this, BrowserActivity.class));
                } catch (Exception ignored) {
                }
            });
        }

        @JavascriptInterface
        public void notifyAttention(String cap, String title, String body) {
            if (!checkCap(cap)) return;
            SaisoeService.showAttentionNotification(MainActivity.this, title, body);
        }

        @JavascriptInterface
        public void setTheme(String cap, String resolvedTheme) {
            if (!checkCap(cap)) return;
            handler.post(() -> applySystemTheme(resolvedTheme));
        }

        @JavascriptInterface
        public void reloadWebApp(String cap) {
            if (!checkCap(cap)) return;
            handler.post(() -> {
                if (webView != null) {
                    webView.clearCache(true);
                    webView.loadUrl(LOOPBACK_ORIGIN + "/?token=" + Uri.encode(hostToken) + "&ota=" + System.currentTimeMillis());
                }
            });
        }

        @JavascriptInterface
        public boolean canInstallApks(String cap) {
            if (!checkCap(cap)) return false;
            return Build.VERSION.SDK_INT < Build.VERSION_CODES.O || getPackageManager().canRequestPackageInstalls();
        }

        @JavascriptInterface
        public String installApk(String cap, String fileName) {
            if (!checkCap(cap)) return "not_found";
            if (ApkFileProvider.resolveSafeApk(MainActivity.this, fileName) == null) {
                return "not_found";
            }
            if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.O && !getPackageManager().canRequestPackageInstalls()) {
                pendingApkFileName = fileName;
                handler.post(() -> {
                    try {
                        Intent i = new Intent(Settings.ACTION_MANAGE_UNKNOWN_APP_SOURCES);
                        i.setData(Uri.parse("package:" + getPackageName()));
                        startActivityForResult(i, REQ_INSTALL_UNKNOWN_APPS);
                    } catch (Exception e) {
                        pendingApkFileName = null;
                    }
                });
                return "needs_permission";
            }
            handler.post(() -> launchApkInstaller(fileName));
            return "started";
        }

        @JavascriptInterface
        public boolean hasVoiceDictation(String cap) {
            if (!checkCap(cap)) return false;
            try {
                Intent i = new Intent(RecognizerIntent.ACTION_RECOGNIZE_SPEECH);
                return i.resolveActivity(getPackageManager()) != null;
            } catch (Exception e) {
                return false;
            }
        }

        @JavascriptInterface
        public boolean startVoiceDictation(String cap, String languageTag) {
            if (!checkCap(cap)) return false;
            Intent i = new Intent(RecognizerIntent.ACTION_RECOGNIZE_SPEECH);
            i.putExtra(RecognizerIntent.EXTRA_LANGUAGE_MODEL, RecognizerIntent.LANGUAGE_MODEL_FREE_FORM);
            String lang = (languageTag != null && !languageTag.trim().isEmpty())
                    ? languageTag.trim()
                    : Locale.getDefault().toLanguageTag();
            i.putExtra(RecognizerIntent.EXTRA_LANGUAGE, lang);
            i.putExtra(RecognizerIntent.EXTRA_PROMPT, "Speak your prompt…");
            if (i.resolveActivity(getPackageManager()) == null) {
                return false;
            }
            handler.post(() -> {
                try {
                    startActivityForResult(i, REQ_VOICE_DICTATION);
                } catch (ActivityNotFoundException ignored) {
                }
            });
            return true;
        }
    }

    private void applySystemTheme(String resolvedTheme) {
        boolean isLight = "light".equals(resolvedTheme);
        getSharedPreferences(PREFS_UI, MODE_PRIVATE)
                .edit()
                .putString(KEY_THEME, isLight ? "light" : "dark")
                .apply();
        if (webView != null) {
            webView.setBackgroundColor(Color.parseColor(isLight ? "#FFFFFF" : "#111112"));
        }
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.LOLLIPOP) {
            Window w = getWindow();
            w.setStatusBarColor(Color.parseColor(isLight ? "#FFFFFF" : "#111112"));
            w.setNavigationBarColor(Color.parseColor(isLight ? "#FFFFFF" : "#111112"));
            View decor = w.getDecorView();
            int flags = decor.getSystemUiVisibility();
            if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.M) {
                if (isLight) {
                    flags |= View.SYSTEM_UI_FLAG_LIGHT_STATUS_BAR;
                } else {
                    flags &= ~View.SYSTEM_UI_FLAG_LIGHT_STATUS_BAR;
                }
            }
            if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.O) {
                if (isLight) {
                    flags |= View.SYSTEM_UI_FLAG_LIGHT_NAVIGATION_BAR;
                } else {
                    flags &= ~View.SYSTEM_UI_FLAG_LIGHT_NAVIGATION_BAR;
                }
            }
            decor.setSystemUiVisibility(flags);
        }
    }
}
