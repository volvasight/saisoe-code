package id.volvasight.saisoecode;

import android.annotation.SuppressLint;
import android.app.Activity;
import android.graphics.Bitmap;
import android.graphics.Canvas;
import android.graphics.Color;
import android.net.Uri;
import android.os.Build;
import android.os.Bundle;
import android.os.Handler;
import android.os.Looper;
import android.util.Base64;
import android.view.View;
import android.view.ViewGroup;
import android.webkit.WebChromeClient;
import android.webkit.WebResourceRequest;
import android.webkit.WebSettings;
import android.webkit.WebView;
import android.webkit.WebViewClient;
import android.graphics.drawable.GradientDrawable;
import android.view.Gravity;
import android.view.inputmethod.EditorInfo;
import android.widget.EditText;
import android.widget.FrameLayout;
import android.widget.HorizontalScrollView;
import android.widget.LinearLayout;
import android.widget.PopupMenu;
import android.widget.ProgressBar;
import android.widget.TextView;
import android.widget.Toast;

import org.json.JSONArray;

import java.util.ArrayList;
import java.util.List;
import org.json.JSONObject;

import java.io.BufferedReader;
import java.io.ByteArrayOutputStream;
import java.io.InputStreamReader;
import java.io.OutputStream;
import java.net.HttpURLConnection;
import java.net.URL;
import java.nio.charset.StandardCharsets;

/**
 * Agent browser: a WebView with its own profile (data directory suffix),
 * driven by daemon commands queued from saisoe-ctl browser_* MCP tools.
 * The user can watch, take over manually (URL bar), or stop it.
 *
 * Policy mirrors the daemon: http/https only, the daemon's own loopback
 * port is refused, other localhost ports are allowed for dev previews,
 * downloads never start.
 */
public class BrowserActivity extends Activity {
    private WebView webView;
    private final List<WebView> tabs = new ArrayList<>();
    private int activeTab = 0;
    private LinearLayout tabStrip;
    private FrameLayout webContainer;
    private EditText urlBar;
    private TextView lockView;
    private TextView backBtn;
    private TextView fwdBtn;
    private ProgressBar progress;
    private String hostToken;
    private volatile boolean polling = true;
    private volatile boolean pageLoading = false;
    private final Handler handler = new Handler(Looper.getMainLooper());

    @SuppressLint("SetJavaScriptEnabled")
    @Override
    protected void onCreate(Bundle savedInstanceState) {
        super.onCreate(savedInstanceState);
        hostToken = SaisoeService.readOrCreateToken(this);
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.P) {
            try {
                WebView.setDataDirectorySuffix("browser");
            } catch (Exception ignored) {
            }
        }

        LinearLayout root = new LinearLayout(this);
        root.setOrientation(LinearLayout.VERTICAL);
        root.setBackgroundColor(Color.parseColor("#202124"));

        // Chrome-like tab strip: active tab, close (x), new tab (+).
        HorizontalScrollView tabScroll = new HorizontalScrollView(this);
        tabScroll.setHorizontalScrollBarEnabled(false);
        tabStrip = new LinearLayout(this);
        tabStrip.setOrientation(LinearLayout.HORIZONTAL);
        tabStrip.setGravity(Gravity.CENTER_VERTICAL);
        tabStrip.setPadding(dp(4), dp(4), dp(4), 0);
        tabScroll.addView(tabStrip);
        root.addView(tabScroll);

        // Chrome-like headbar: one slim dark row, round URL pill.
        LinearLayout bar = new LinearLayout(this);
        bar.setOrientation(LinearLayout.HORIZONTAL);
        bar.setGravity(Gravity.CENTER_VERTICAL);
        bar.setPadding(dp(4), dp(6), dp(4), dp(6));
        backBtn = iconButton("\u2190", v -> {
            if (webView != null && webView.canGoBack()) webView.goBack();
            else minimize();
        });
        bar.addView(backBtn);
        fwdBtn = iconButton("\u2192", v -> {
            if (webView != null && webView.canGoForward()) webView.goForward();
        });
        bar.addView(fwdBtn);
        bar.addView(iconButton("\u21bb", v -> {
            if (webView != null) webView.reload();
        }));

        LinearLayout pill = new LinearLayout(this);
        pill.setOrientation(LinearLayout.HORIZONTAL);
        pill.setGravity(Gravity.CENTER_VERTICAL);
        GradientDrawable pillBg = new GradientDrawable();
        pillBg.setColor(Color.parseColor("#303134"));
        pillBg.setCornerRadius(dp(24));
        pill.setBackground(pillBg);
        pill.setPadding(dp(12), 0, dp(8), 0);
        lockView = new TextView(this);
        lockView.setText("\uD83D\uDD12");
        lockView.setTextSize(12);
        pill.addView(lockView);
        urlBar = new EditText(this);
        urlBar.setHint("Search or type URL");
        urlBar.setSingleLine(true);
        urlBar.setTextColor(Color.WHITE);
        urlBar.setHintTextColor(Color.parseColor("#9aa0a6"));
        urlBar.setTextSize(14);
        urlBar.setBackgroundColor(Color.TRANSPARENT);
        urlBar.setImeOptions(EditorInfo.IME_ACTION_GO);
        urlBar.setOnEditorActionListener((v, actionId, event) -> {
            String u = urlBar.getText().toString().trim();
            if (!u.isEmpty()) {
                if (!u.contains("://")) u = "https://" + u;
                if (isAllowedUrl(u)) webView.loadUrl(u);
                else setStatus("Blocked URL (http/https only, daemon port refused)");
            }
            return true;
        });
        pill.addView(urlBar, new LinearLayout.LayoutParams(
                0, ViewGroup.LayoutParams.WRAP_CONTENT, 1f));
        LinearLayout.LayoutParams pillLp = new LinearLayout.LayoutParams(
                0, dp(44), 1f);
        pillLp.setMargins(dp(4), 0, dp(4), 0);
        bar.addView(pill, pillLp);

        bar.addView(iconButton("\u22ee", v -> {
            PopupMenu menu = new PopupMenu(this, v);
            menu.getMenu().add("Minimize");
            menu.getMenu().add("9router dashboard");
            menu.getMenu().add("Stop browser");
            menu.setOnMenuItemClickListener(item -> {
                String t = String.valueOf(item.getTitle());
                if (t.equals("Minimize")) minimize();
                else if (t.equals("9router dashboard")) webView.loadUrl("http://127.0.0.1:20128");
                else if (t.equals("Stop browser")) {
                    webView.stopLoading();
                    new Thread(() -> postJson("/api/browser/stop", new JSONObject())).start();
                    finish();
                }
                return true;
            });
            menu.show();
        }));
        root.addView(bar);

        progress = new ProgressBar(this, null, android.R.attr.progressBarStyleHorizontal);
        progress.setMax(100);
        progress.setProgress(0);
        root.addView(progress, new LinearLayout.LayoutParams(
                ViewGroup.LayoutParams.MATCH_PARENT, dp(2)));

        webContainer = new FrameLayout(this);
        root.addView(webContainer, new LinearLayout.LayoutParams(
                ViewGroup.LayoutParams.MATCH_PARENT, 0, 1f));
        setContentView(root);
        newTab("about:blank");

        new Thread(this::pollLoop, "saisoe-browser-poll").start();
    }

    @Override
    protected void onDestroy() {
        polling = false;
        for (WebView t : tabs) t.destroy();
        tabs.clear();
        webView = null;
        super.onDestroy();
    }

    @Override
    protected void onNewIntent(android.content.Intent intent) {
        super.onNewIntent(intent);
        setIntent(intent);
        // Reopening (header globe, engine command) shows the SAME page:
        // never reload from scratch here.
    }

    @Override
    protected void onResume() {
        super.onResume();
        reportVisibility(true);
    }

    @Override
    protected void onPause() {
        reportVisibility(false);
        super.onPause();
    }

    /** Back to the main app WITHOUT closing the page: this activity has
     *  its own task, so moving it to back keeps the WebView, session and
     *  cookies alive. Only Stop (or browser_close) finishes it. */
    private void minimize() {
        if (!moveTaskToBack(true)) {
            // Fallback: bring the main activity forward.
            android.content.Intent main = new android.content.Intent(this, MainActivity.class);
            main.addFlags(android.content.Intent.FLAG_ACTIVITY_NEW_TASK
                    | android.content.Intent.FLAG_ACTIVITY_REORDER_TO_FRONT);
            startActivity(main);
        }
    }

    private void reportVisibility(boolean visible) {
        new Thread(() -> {
            try {
                JSONObject body = new JSONObject();
                body.put("visible", visible);
                postJson("/api/browser/visibility", body);
            } catch (Exception ignored) {
            }
        }).start();
    }

    @Override
    public void onBackPressed() {
        if (webView != null && webView.canGoBack()) {
            webView.goBack();
        } else {
            minimize();
        }
    }

    private int dp(int v) {
        return Math.round(v * getResources().getDisplayMetrics().density);
    }

    private TextView iconButton(String glyph, View.OnClickListener click) {
        TextView b = new TextView(this);
        b.setText(glyph);
        b.setTextColor(Color.parseColor("#e8eaed"));
        b.setTextSize(20);
        b.setGravity(Gravity.CENTER);
        b.setOnClickListener(click);
        b.setLayoutParams(new LinearLayout.LayoutParams(dp(40), dp(44)));
        return b;
    }

    private void updateChrome(String url) {
        if (lockView != null) {
            lockView.setText(url != null && url.startsWith("https://")
                    ? "\uD83D\uDD12" : "\u26a0");
        }
        if (backBtn != null) backBtn.setAlpha(webView != null && webView.canGoBack() ? 1f : 0.45f);
        if (fwdBtn != null) fwdBtn.setAlpha(webView != null && webView.canGoForward() ? 1f : 0.45f);
    }

    private void setStatus(String s) {
        handler.post(() -> Toast.makeText(this, s, Toast.LENGTH_SHORT).show());
    }

    static boolean isAllowedUrl(String url) {
        if (url == null) return false;
        if (url.equals("about:blank")) return true;
        Uri uri = Uri.parse(url);
        String scheme = uri.getScheme();
        if (!"http".equals(scheme) && !"https".equals(scheme)) return false;
        String host = uri.getHost();
        if (host == null || host.isEmpty()) return false;
        if (uri.getUserInfo() != null) return false;
        int port = uri.getPort();
        if (port == -1) port = "https".equals(scheme) ? 443 : 80;
        boolean loopback = host.equals("127.0.0.1") || host.equals("localhost") || host.equals("::1");
        return !(loopback && port == SaisoeService.DAEMON_PORT);
    }



    /** Interactive-element snapshot (agent-browser pattern): assigns
     *  stable refs @e1.. via data-saisoe-ref so click/type/annotate
     *  can target the same numbers. */
    private static final String SNAPSHOT_JS =
            "(function(){var sel='a[href],button,input,textarea,select,[role=button],[role=link],[onclick]';"
            + "var els=document.querySelectorAll(sel);var out=[];var n=0;"
            + "for(var i=0;i<els.length&&n<200;i++){var el=els[i];var r=el.getBoundingClientRect();"
            + "if(r.width===0&&r.height===0)continue;"
            + "n++;el.setAttribute('data-saisoe-ref','e'+n);"
            + "var role=el.getAttribute('role')||el.tagName.toLowerCase();"
            + "var text=(el.innerText||el.value||el.placeholder||el.getAttribute('aria-label')||'').trim().slice(0,120);"
            + "out.push({ref:'@e'+n,role:role,text:text,"
            + "selector:'[data-saisoe-ref=\"e'+n+'\"]',"
            + "x:Math.round(r.x),y:Math.round(r.y),w:Math.round(r.width),h:Math.round(r.height)});}"
            + "return JSON.stringify({title:document.title,url:location.href,elements:out});})()";

    private static String resolveRef(String selector) {
        if (selector != null && selector.startsWith("@e")) {
            return "[data-saisoe-ref=\"" + selector.substring(1) + "\"]";
        }
        return selector;
    }

    // ---- tabs ----

    @SuppressLint("SetJavaScriptEnabled")
    private WebView makeWebView() {
        WebView w = new WebView(this);
        WebSettings ws = w.getSettings();
        ws.setJavaScriptEnabled(true);
        ws.setDomStorageEnabled(true);
        ws.setAllowFileAccess(false);
        ws.setAllowContentAccess(false);
        ws.setDatabaseEnabled(true);
        ws.setMediaPlaybackRequiresUserGesture(true);
        w.setWebChromeClient(new WebChromeClient() {
            @Override
            public void onProgressChanged(WebView view, int newProgress) {
                if (view != webView) return;
                handler.post(() -> {
                    progress.setProgress(newProgress);
                    progress.setVisibility(newProgress >= 100 ? View.GONE : View.VISIBLE);
                });
            }
        });
        w.setDownloadListener((url, userAgent, contentDisposition, mimeType, contentLength) ->
                setStatus("Download blocked: " + url));
        w.setWebViewClient(new WebViewClient() {
            @Override
            public boolean shouldOverrideUrlLoading(WebView view, WebResourceRequest request) {
                Uri uri = request.getUrl();
                if (uri == null) return true;
                if (isAllowedUrl(uri.toString())) return false;
                setStatus("Blocked navigation: " + uri);
                return true;
            }

            @Override
            public void onPageStarted(WebView view, String url, Bitmap favicon) {
                if (view == webView) pageLoading = true;
                handler.post(() -> {
                    if (view == webView) {
                        urlBar.setText(url);
                        updateChrome(url);
                    }
                    refreshTabStrip();
                });
            }

            @Override
            public void onPageFinished(WebView view, String url) {
                if (view == webView) pageLoading = false;
                handler.post(() -> {
                    if (view == webView) {
                        urlBar.setText(url);
                        updateChrome(url);
                    }
                    refreshTabStrip();
                });
            }
        });
        return w;
    }

    private void newTab(String url) {
        WebView w = makeWebView();
        tabs.add(w);
        switchTab(tabs.size() - 1);
        w.loadUrl(url);
    }

    private void switchTab(int index) {
        if (index < 0 || index >= tabs.size()) return;
        activeTab = index;
        webView = tabs.get(index);
        webContainer.removeAllViews();
        webContainer.addView(webView, new FrameLayout.LayoutParams(
                ViewGroup.LayoutParams.MATCH_PARENT, ViewGroup.LayoutParams.MATCH_PARENT));
        String url = webView.getUrl();
        urlBar.setText(url != null ? url : "");
        updateChrome(url);
        refreshTabStrip();
    }

    private void closeTab(int index) {
        if (index < 0 || index >= tabs.size()) return;
        WebView w = tabs.remove(index);
        if (w.getParent() != null) ((ViewGroup) w.getParent()).removeView(w);
        w.destroy();
        if (tabs.isEmpty()) {
            newTab("about:blank");
            return;
        }
        switchTab(Math.min(index, tabs.size() - 1));
    }

    private void refreshTabStrip() {
        if (tabStrip == null) return;
        tabStrip.removeAllViews();
        for (int i = 0; i < tabs.size(); i++) {
            final int idx = i;
            WebView w = tabs.get(i);
            String title = w.getTitle();
            if (title == null || title.isEmpty()) {
                String u = w.getUrl();
                title = (u == null || u.equals("about:blank")) ? "New tab" : u;
            }
            if (title.length() > 24) title = title.substring(0, 24) + "\u2026";
            LinearLayout chip = new LinearLayout(this);
            chip.setOrientation(LinearLayout.HORIZONTAL);
            chip.setGravity(Gravity.CENTER_VERTICAL);
            GradientDrawable bg = new GradientDrawable();
            bg.setColor(Color.parseColor(i == activeTab ? "#303134" : "#202124"));
            bg.setCornerRadius(dp(8));
            chip.setBackground(bg);
            chip.setPadding(dp(10), dp(4), dp(4), dp(4));
            TextView label = new TextView(this);
            label.setText(title);
            label.setTextColor(Color.parseColor(i == activeTab ? "#e8eaed" : "#9aa0a6"));
            label.setTextSize(13);
            label.setSingleLine(true);
            label.setOnClickListener(v -> switchTab(idx));
            chip.addView(label);
            TextView close = new TextView(this);
            close.setText("\u00d7");
            close.setTextColor(Color.parseColor("#9aa0a6"));
            close.setTextSize(16);
            close.setGravity(Gravity.CENTER);
            close.setLayoutParams(new LinearLayout.LayoutParams(dp(28), dp(32)));
            close.setOnClickListener(v -> closeTab(idx));
            chip.addView(close);
            LinearLayout.LayoutParams lp = new LinearLayout.LayoutParams(
                    ViewGroup.LayoutParams.WRAP_CONTENT, dp(36));
            lp.setMargins(0, 0, dp(4), 0);
            tabStrip.addView(chip, lp);
        }
        TextView plus = new TextView(this);
        plus.setText("+");
        plus.setTextColor(Color.parseColor("#e8eaed"));
        plus.setTextSize(20);
        plus.setGravity(Gravity.CENTER);
        plus.setLayoutParams(new LinearLayout.LayoutParams(dp(40), dp(36)));
        plus.setOnClickListener(v -> newTab("about:blank"));
        tabStrip.addView(plus);
    }

    // ---- daemon command polling ----

    private void pollLoop() {
        while (polling) {
            try {
                JSONObject resp = getJson("/api/browser/next");
                JSONObject cmd = resp != null ? resp.optJSONObject("command") : null;
                if (cmd != null) {
                    execute(cmd);
                } else {
                    Thread.sleep(700);
                }
            } catch (Exception e) {
                try {
                    Thread.sleep(1500);
                } catch (InterruptedException ignored) {
                    return;
                }
            }
        }
    }

    private void execute(JSONObject cmd) {
        String id = cmd.optString("id", "");
        String action = cmd.optString("action", "");
        JSONObject args = cmd.optJSONObject("args");
        if (args == null) args = new JSONObject();
        try {
            switch (action) {
                case "open": {
                    String url = args.optString("url", "");
                    if (!isAllowedUrl(url)) throw new Exception("blocked URL: " + url);
                    pageLoading = true;
                    boolean newTab = args.optBoolean("new_tab", false);
                    handler.post(() -> {
                        if (newTab) newTab(url);
                        else webView.loadUrl(url);
                    });
                    waitPageLoaded(30_000);
                    reply(id, true, pageInfo(), null);
                    break;
                }
                case "text": {
                    String js = "(function(){var links=[];var as=document.querySelectorAll('a[href]');"
                            + "for(var i=0;i<as.length&&links.length<200;i++){links.push({text:(as[i].innerText||'').trim().slice(0,120),href:as[i].href});}"
                            + "return JSON.stringify({title:document.title,url:location.href,"
                            + "text:(document.body?document.body.innerText:'').slice(0,60000),links:links});})()";
                    String raw = evalJs(js, 15_000);
                    reply(id, true, new JSONObject(raw), null);
                    break;
                }
                case "snapshot": {
                    String raw = evalJs(SNAPSHOT_JS, 15_000);
                    JSONObject snap = new JSONObject(raw);
                    JSONObject info = pageInfo();
                    info.put("elements", snap.optJSONArray("elements"));
                    reply(id, true, info, null);
                    break;
                }
                case "click": {
                    String selector = resolveRef(args.optString("selector", ""));
                    String text = args.optString("text", "");
                    String js = "(function(){var el=null;"
                            + "var sel=" + JSONObject.quote(selector) + ";var txt=" + JSONObject.quote(text) + ";"
                            + "if(sel){try{el=document.querySelector(sel);}catch(e){return JSON.stringify({found:false,error:String(e)});}}"
                            + "if(!el&&txt){var all=document.querySelectorAll('a,button,[role=button],input[type=submit],input[type=button]');"
                            + "for(var i=0;i<all.length;i++){var t=(all[i].innerText||all[i].value||'').trim();"
                            + "if(t===txt||t.indexOf(txt)>=0){el=all[i];break;}}}"
                            + "if(!el)return JSON.stringify({found:false});"
                            + "el.scrollIntoView();el.click();"
                            + "return JSON.stringify({found:true,tag:el.tagName,text:(el.innerText||el.value||'').trim().slice(0,120)});})()";
                    String raw = evalJs(js, 15_000);
                    JSONObject out = new JSONObject(raw);
                    if (!out.optBoolean("found", false)) {
                        throw new Exception("element not found for click");
                    }
                    Thread.sleep(900);
                    waitPageLoaded(15_000);
                    JSONObject info = pageInfo();
                    info.put("clicked", out);
                    reply(id, true, info, null);
                    break;
                }
                case "type": {
                    String selector = resolveRef(args.optString("selector", ""));
                    String text = args.optString("text", "");
                    boolean submit = args.optBoolean("submit", false);
                    String js = "(function(){var el=document.querySelector(" + JSONObject.quote(selector) + ");"
                            + "if(!el)return JSON.stringify({found:false});"
                            + "el.focus();"
                            + "var proto=el.tagName==='TEXTAREA'?HTMLTextAreaElement.prototype:HTMLInputElement.prototype;"
                            + "var setter=Object.getOwnPropertyDescriptor(proto,'value');"
                            + "if(setter&&setter.set){setter.set.call(el," + JSONObject.quote(text) + ");}"
                            + "else{el.value=" + JSONObject.quote(text) + ";}"
                            + "el.dispatchEvent(new Event('input',{bubbles:true}));"
                            + "el.dispatchEvent(new Event('change',{bubbles:true}));"
                            + (submit
                                ? "if(el.form){el.form.requestSubmit?el.form.requestSubmit():el.form.submit();}"
                                  + "else{el.dispatchEvent(new KeyboardEvent('keydown',{key:'Enter',bubbles:true}));}"
                                : "")
                            + "return JSON.stringify({found:true,value:el.value});})()";
                    String raw = evalJs(js, 15_000);
                    JSONObject out = new JSONObject(raw);
                    if (!out.optBoolean("found", false)) {
                        throw new Exception("element not found for type: " + selector);
                    }
                    if (submit) {
                        Thread.sleep(900);
                        waitPageLoaded(15_000);
                    }
                    JSONObject info = pageInfo();
                    info.put("typed", out);
                    reply(id, true, info, null);
                    break;
                }
                case "screenshot": {
                    final JSONArray[] labels = new JSONArray[1];
                    if (args.optBoolean("annotate", false)) {
                        String raw = evalJs(SNAPSHOT_JS, 15_000);
                        labels[0] = new JSONObject(raw).optJSONArray("elements");
                    }
                    final String[] b64 = new String[1];
                    final Exception[] err = new Exception[1];
                    handler.post(() -> {
                        try {
                            int w = webView.getWidth();
                            int h = webView.getHeight();
                            if (w <= 0 || h <= 0) throw new Exception("browser view has no size yet");
                            Bitmap bmp = Bitmap.createBitmap(w, h, Bitmap.Config.ARGB_8888);
                            Canvas canvas = new Canvas(bmp);
                            canvas.drawColor(Color.WHITE);
                            webView.draw(canvas);
                            if (labels[0] != null) {
                                float scale = webView.getScale();
                                android.graphics.Paint box = new android.graphics.Paint();
                                box.setColor(Color.parseColor("#e8710a"));
                                box.setStyle(android.graphics.Paint.Style.STROKE);
                                box.setStrokeWidth(3f);
                                android.graphics.Paint bg = new android.graphics.Paint();
                                bg.setColor(Color.parseColor("#e8710a"));
                                android.graphics.Paint fg = new android.graphics.Paint();
                                fg.setColor(Color.WHITE);
                                fg.setTextSize(28f);
                                fg.setFakeBoldText(true);
                                for (int i = 0; i < labels[0].length(); i++) {
                                    JSONObject el = labels[0].optJSONObject(i);
                                    if (el == null) continue;
                                    float x = (float) (el.optDouble("x") * scale);
                                    float y = (float) (el.optDouble("y") * scale);
                                    float ew = (float) (el.optDouble("w") * scale);
                                    float eh = (float) (el.optDouble("h") * scale);
                                    if (y > h || x > w) continue;
                                    canvas.drawRect(x, y, x + ew, y + eh, box);
                                    String label = el.optString("ref", "").replace("@", "");
                                    float tw = fg.measureText(label) + 12f;
                                    canvas.drawRect(x, Math.max(0, y - 34f), x + tw, Math.max(34f, y), bg);
                                    canvas.drawText(label, x + 6f, Math.max(26f, y - 8f), fg);
                                }
                            }
                            ByteArrayOutputStream bos = new ByteArrayOutputStream();
                            bmp.compress(Bitmap.CompressFormat.PNG, 100, bos);
                            bmp.recycle();
                            b64[0] = Base64.encodeToString(bos.toByteArray(), Base64.NO_WRAP);
                        } catch (Exception e) {
                            err[0] = e;
                        }
                        synchronized (b64) {
                            b64.notifyAll();
                        }
                    });
                    synchronized (b64) {
                        b64.wait(15_000);
                    }
                    if (err[0] != null) throw err[0];
                    if (b64[0] == null) throw new Exception("screenshot timed out");
                    JSONObject info = pageInfo();
                    info.put("png_base64", b64[0]);
                    reply(id, true, info, null);
                    break;
                }
                case "eval": {
                    String script = args.optString("script", "");
                    String js = "(function(){try{var r=eval(" + JSONObject.quote(script) + ");"
                            + "return JSON.stringify({value:String(r).slice(0,20000)});}"
                            + "catch(e){return JSON.stringify({error:String(e)});}})()";
                    String raw = evalJs(js, 15_000);
                    JSONObject out = new JSONObject(raw);
                    if (out.has("error")) throw new Exception(out.optString("error"));
                    JSONObject info = pageInfo();
                    info.put("value", out.optString("value", ""));
                    reply(id, true, info, null);
                    break;
                }
                case "close": {
                    JSONObject info = new JSONObject();
                    info.put("closed", true);
                    reply(id, true, info, null);
                    handler.post(this::finish);
                    break;
                }
                default:
                    throw new Exception("unknown browser action " + action);
            }
        } catch (Exception e) {
            reply(id, false, null, e.getMessage() != null ? e.getMessage() : String.valueOf(e));
        }
    }

    private JSONObject pageInfo() throws Exception {
        final JSONObject[] out = new JSONObject[1];
        handler.post(() -> {
            try {
                JSONObject o = new JSONObject();
                o.put("url", webView.getUrl() != null ? webView.getUrl() : "");
                o.put("title", webView.getTitle() != null ? webView.getTitle() : "");
                JSONArray tabArr = new JSONArray();
                for (int i = 0; i < tabs.size(); i++) {
                    JSONObject t = new JSONObject();
                    WebView w = tabs.get(i);
                    t.put("index", i);
                    t.put("active", i == activeTab);
                    t.put("url", w.getUrl() != null ? w.getUrl() : "");
                    t.put("title", w.getTitle() != null ? w.getTitle() : "");
                    tabArr.put(t);
                }
                o.put("tabs", tabArr);
                o.put("active_tab", activeTab);
                out[0] = o;
            } catch (Exception ignored) {
                out[0] = new JSONObject();
            }
            synchronized (out) {
                out.notifyAll();
            }
        });
        synchronized (out) {
            out.wait(5_000);
        }
        return out[0] != null ? out[0] : new JSONObject();
    }

    private void waitPageLoaded(long timeoutMs) throws InterruptedException {
        long deadline = System.currentTimeMillis() + timeoutMs;
        Thread.sleep(400);
        while (pageLoading && System.currentTimeMillis() < deadline) {
            Thread.sleep(200);
        }
    }

    private String evalJs(String js, long timeoutMs) throws Exception {
        final String[] result = new String[1];
        handler.post(() -> webView.evaluateJavascript(js, value -> {
            synchronized (result) {
                result[0] = value;
                result.notifyAll();
            }
        }));
        synchronized (result) {
            result.wait(timeoutMs);
        }
        if (result[0] == null || result[0].equals("null")) {
            throw new Exception("page JavaScript returned nothing (page may still be loading)");
        }
        // evaluateJavascript returns a JSON-encoded string.
        return new JSONArray("[" + result[0] + "]").optString(0, result[0]);
    }

    private void reply(String id, boolean ok, JSONObject result, String error) {
        try {
            JSONObject body = new JSONObject();
            body.put("id", id);
            body.put("ok", ok);
            if (result != null) body.put("result", result);
            if (error != null) body.put("error", error);
            postJson("/api/browser/result", body);
        } catch (Exception ignored) {
        }
    }

    private JSONObject getJson(String path) {
        HttpURLConnection conn = null;
        try {
            URL url = new URL("http://" + SaisoeService.DAEMON_HOST + ":" + SaisoeService.DAEMON_PORT + path);
            conn = (HttpURLConnection) url.openConnection();
            conn.setConnectTimeout(3000);
            conn.setReadTimeout(5000);
            conn.setRequestProperty("Authorization", "Bearer " + hostToken);
            if (conn.getResponseCode() != 200) return null;
            StringBuilder sb = new StringBuilder();
            try (BufferedReader br = new BufferedReader(new InputStreamReader(conn.getInputStream(), StandardCharsets.UTF_8))) {
                String line;
                while ((line = br.readLine()) != null) sb.append(line);
            }
            return new JSONObject(sb.toString());
        } catch (Exception e) {
            return null;
        } finally {
            if (conn != null) conn.disconnect();
        }
    }

    private void postJson(String path, JSONObject body) {
        HttpURLConnection conn = null;
        try {
            URL url = new URL("http://" + SaisoeService.DAEMON_HOST + ":" + SaisoeService.DAEMON_PORT + path);
            conn = (HttpURLConnection) url.openConnection();
            conn.setRequestMethod("POST");
            conn.setConnectTimeout(3000);
            conn.setReadTimeout(10000);
            conn.setDoOutput(true);
            conn.setRequestProperty("Authorization", "Bearer " + hostToken);
            conn.setRequestProperty("Content-Type", "application/json");
            try (OutputStream os = conn.getOutputStream()) {
                os.write(body.toString().getBytes(StandardCharsets.UTF_8));
            }
            conn.getResponseCode();
        } catch (Exception ignored) {
        } finally {
            if (conn != null) conn.disconnect();
        }
    }
}
