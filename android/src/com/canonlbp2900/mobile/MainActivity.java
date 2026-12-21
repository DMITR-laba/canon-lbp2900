package com.canonlbp2900.mobile;

import android.app.Activity;
import android.content.Context;
import android.content.Intent;
import android.content.SharedPreferences;
import android.database.Cursor;
import android.graphics.Color;
import android.net.ConnectivityManager;
import android.net.Network;
import android.net.NetworkCapabilities;
import android.net.Uri;
import android.net.wifi.WifiManager;
import android.os.Build;
import android.os.Bundle;
import android.os.Handler;
import android.os.Looper;
import android.provider.OpenableColumns;
import android.webkit.JavascriptInterface;
import android.webkit.WebSettings;
import android.webkit.WebView;
import android.webkit.WebViewClient;
import android.widget.LinearLayout;

import org.json.JSONArray;
import org.json.JSONObject;

import java.io.ByteArrayOutputStream;
import java.io.DataOutputStream;
import java.io.InputStream;
import java.io.OutputStream;
import java.net.DatagramPacket;
import java.net.DatagramSocket;
import java.net.HttpURLConnection;
import java.net.InetAddress;
import java.net.URL;
import java.nio.charset.StandardCharsets;
import java.util.UUID;
import java.util.concurrent.ExecutorService;
import java.util.concurrent.Executors;

public class MainActivity extends Activity {
    private static final String PREFS_NAME = "canon_lbp2900_mobile";
    private static final String KEY_CLIENT_ID = "client_id";
    private static final String KEY_TOKEN = "token";
    private static final String KEY_HOST = "host";
    private static final String KEY_PORT = "port";
    private static final String KEY_SERVER_NAME = "server_name";
    private static final String KEY_MAC = "mac";
    private static final String KEY_TS_HOST = "ts_host";
    private static final int REQ_PICK_FILE = 1001;
    private static final int REQ_INSTALL_PACKAGES = 1002;
    private static final int UDP_DISCOVERY_PORT = 16311;
    private static final int LOCAL_VERSION_CODE = 4;
    private static final String LOCAL_VERSION_NAME = "3.2.1";

    private final ExecutorService executor = Executors.newCachedThreadPool();
    private final Handler mainHandler = new Handler(Looper.getMainLooper());

    private SharedPreferences prefs;
    private WebView webView;
    private boolean webReady = false;

    private String clientId;
    private String authToken = "";
    private String serverHost = "";
    private String remoteUrl = "";
    private int serverPort = 16310;
    private String serverName = "";
    private String serverMac = "";

    private String pendingFileName = "";
    private String pendingFileMime = "application/pdf";
    private String pendingFileMeta = "";
    private byte[] pendingFileBytes = null;
    private JSONObject lastProfileJson = null;

    // Live UI snapshot
    private String lastHealth = "";
    private String lastStatusMessage = "";
    private String activeEndpoint = "";
    private Integer tonerPercent = null;
    private Integer tonerPages = null;
    private int pagesToday = 0;
    private boolean waitingDuplex = false;
    private boolean updateAvailable = false;
    private String latestAndroidVersionName = "";
    private String latestApkSha256 = "";
    private volatile boolean pendingInstallAfterPermission = false;
    private volatile boolean updateDownloading = false;
    private JSONArray cachedJobs = new JSONArray();
    private JSONArray cachedHistory = new JSONArray();
    private JSONArray cachedDaily30d = new JSONArray();
    private Integer estimatedDaysLeft = null;
    private String lastLog = "Готово к работе.";

    private final Runnable pollRunnable = new Runnable() {
        @Override
        public void run() {
            if (isPaired()) {
                refreshStatusAndJobs(false);
            }
            mainHandler.postDelayed(this, 4500);
        }
    };

    @Override
    protected void onCreate(Bundle savedInstanceState) {
        super.onCreate(savedInstanceState);
        prefs = getSharedPreferences(PREFS_NAME, MODE_PRIVATE);
        clientId = prefs.getString(KEY_CLIENT_ID, "");
        if (clientId.isEmpty()) {
            clientId = "android-" + UUID.randomUUID().toString();
            prefs.edit().putString(KEY_CLIENT_ID, clientId).apply();
        }
        loadSavedConnection();

        LinearLayout container = new LinearLayout(this);
        container.setOrientation(LinearLayout.VERTICAL);
        container.setBackgroundColor(Color.parseColor("#16171B"));
        container.setFitsSystemWindows(true);

        webView = new WebView(this);
        webView.setLayoutParams(new LinearLayout.LayoutParams(
                LinearLayout.LayoutParams.MATCH_PARENT,
                LinearLayout.LayoutParams.MATCH_PARENT));
        WebSettings ws = webView.getSettings();
        ws.setJavaScriptEnabled(true);
        ws.setDomStorageEnabled(true);
        ws.setAllowFileAccess(true);
        webView.addJavascriptInterface(new NativeBridge(), "Native");
        webView.setWebViewClient(new WebViewClient() {
            @Override
            public void onPageFinished(WebView view, String url) {
                webReady = true;
                pushState(null, false, false, null);
            }
        });
        container.addView(webView);
        setContentView(container);

        webView.loadUrl("file:///android_asset/mobile.html");
        handleIncomingIntent(getIntent());
        if (isPaired()) {
            refreshStatusAndJobs(true);
        }
    }

    @Override
    protected void onNewIntent(Intent intent) {
        super.onNewIntent(intent);
        setIntent(intent);
        handleIncomingIntent(intent);
    }

    @Override
    protected void onResume() {
        super.onResume();
        mainHandler.removeCallbacks(pollRunnable);
        mainHandler.postDelayed(pollRunnable, 1200);
        if (pendingInstallAfterPermission) {
            pendingInstallAfterPermission = false;
            if (Build.VERSION.SDK_INT < Build.VERSION_CODES.O || getPackageManager().canRequestPackageInstalls()) {
                launchApkInstaller();
            } else {
                postUpdateProgress(0, "Разрешение на установку не выдано", false);
            }
        }
    }

    @Override
    protected void onPause() {
        super.onPause();
        mainHandler.removeCallbacks(pollRunnable);
    }

    @Override
    protected void onDestroy() {
        super.onDestroy();
        executor.shutdownNow();
    }

    private void loadSavedConnection() {
        authToken = prefs.getString(KEY_TOKEN, "");
        serverHost = prefs.getString(KEY_HOST, "");
        remoteUrl = prefs.getString(KEY_TS_HOST, "");
        serverPort = prefs.getInt(KEY_PORT, 16310);
        serverName = prefs.getString(KEY_SERVER_NAME, "");
        serverMac = prefs.getString(KEY_MAC, "");
    }

    private void saveConnection(String host, int port, String token, String name, String mac, String rem) {
        serverHost = host != null ? host.trim() : "";
        remoteUrl = rem != null ? rem.trim() : "";
        serverPort = port;
        authToken = token;
        serverName = name;
        serverMac = mac;
        prefs.edit()
                .putString(KEY_HOST, serverHost)
                .putString(KEY_TS_HOST, remoteUrl)
                .putInt(KEY_PORT, port)
                .putString(KEY_TOKEN, token)
                .putString(KEY_SERVER_NAME, name)
                .putString(KEY_MAC, mac)
                .apply();
    }

    private boolean isPaired() {
        boolean hasTarget = (serverHost != null && !serverHost.trim().isEmpty())
                || (remoteUrl != null && !remoteUrl.trim().isEmpty());
        return hasTarget && authToken != null && !authToken.trim().isEmpty();
    }

    private void pushState(String switchPane, boolean hostUpdated, boolean remoteUpdated, String pinFill) {
        mainHandler.post(() -> {
            if (!webReady || webView == null) return;
            try {
                JSONObject st = new JSONObject();
                st.put("paired", isPaired());
                st.put("host", serverHost);
                st.put("port", serverPort);
                st.put("remoteUrl", remoteUrl);
                st.put("serverName", serverName);
                st.put("appVersionName", LOCAL_VERSION_NAME);
                st.put("health", lastHealth);
                st.put("statusMessage", lastStatusMessage);
                st.put("activeEndpoint", activeEndpoint);
                if (tonerPercent != null) st.put("tonerPercent", tonerPercent);
                if (tonerPages != null) st.put("tonerPages", tonerPages);
                st.put("pagesToday", pagesToday);
                st.put("waitingDuplex", waitingDuplex);
                st.put("updateAvailable", updateAvailable);
                st.put("latestAndroidVersionName", latestAndroidVersionName);
                st.put("selectedFileName", pendingFileName);
                st.put("selectedFileMeta", pendingFileMeta);
                st.put("jobs", cachedJobs);
                st.put("history", cachedHistory);
                st.put("daily30d", cachedDaily30d);
                if (estimatedDaysLeft != null) st.put("estimatedDaysLeft", estimatedDaysLeft);
                st.put("log", lastLog);
                st.put("hostUpdated", hostUpdated);
                st.put("remoteUpdated", remoteUpdated);
                if (pinFill != null) st.put("pin", pinFill);
                if (switchPane != null) st.put("switchPane", switchPane);
                webView.evaluateJavascript("window.renderState(" + st.toString() + ")", null);
            } catch (Exception ignored) {}
        });
    }

    private void log(String msg) {
        lastLog = msg;
        pushState(null, false, false, null);
    }

    private void toast(String msg) {
        mainHandler.post(() -> {
            if (webReady && webView != null) {
                webView.evaluateJavascript("showToast(" + JSONObject.quote(msg) + ")", null);
            }
        });
    }

    public class NativeBridge {
        @JavascriptInterface
        public void onWebReady() {
            webReady = true;
            pushState(null, true, true, null);
        }

        @JavascriptInterface
        public void refreshStatus(boolean verbose) {
            refreshStatusAndJobs(verbose);
        }

        @JavascriptInterface
        public void sendTestPage() {
            MainActivity.this.sendTestPage();
        }

        @JavascriptInterface
        public void sendWol() {
            MainActivity.this.sendWol();
        }

        @JavascriptInterface
        public void continueDuplex() {
            MainActivity.this.continueDuplex();
        }

        @JavascriptInterface
        public void pickFile() {
            MainActivity.this.openFilePicker();
        }

        @JavascriptInterface
        public void uploadAndPrint(int copies, String ranges, int presetIdx, boolean duplex, boolean tonerSave) {
            MainActivity.this.uploadAndPrint(copies, ranges, presetIdx, duplex, tonerSave, 135, 1);
        }

        @JavascriptInterface
        public void uploadAndPrintV2(int copies, String ranges, int presetIdx, boolean duplex, boolean tonerSave, int threshold, int nUp) {
            MainActivity.this.uploadAndPrint(copies, ranges, presetIdx, duplex, tonerSave, threshold, nUp);
        }

        @JavascriptInterface
        public void requestCaptPreview(int page, int threshold, boolean gridBoost, int presetIdx) {
            MainActivity.this.requestCaptPreview(page, threshold, gridBoost, presetIdx);
        }

        @JavascriptInterface
        public void cancelJob(String jobId) {
            MainActivity.this.cancelJob(jobId);
        }

        @JavascriptInterface
        public void discoverServers() {
            MainActivity.this.discoverServers();
        }

        @JavascriptInterface
        public void pairWithInputs(String host, int port, String rem, String pin) {
            String h = host != null ? host.trim() : "";
            String r = rem != null ? rem.trim() : "";
            String p = pin != null ? pin.trim() : "";
            if (!r.isEmpty()) {
                remoteUrl = r;
                prefs.edit().putString(KEY_TS_HOST, r).apply();
            }
            if (h.isEmpty() && !r.isEmpty()) {
                h = r;
            }
            if (h.isEmpty() || p.isEmpty()) {
                toast("Укажите адрес сервера и 6-значный PIN");
                return;
            }
            pairWithServer(h, port > 0 ? port : 16310, p);
        }

        @JavascriptInterface
        public void downloadApkUpdate() {
            MainActivity.this.startInAppApkUpdate();
        }
    }

    private void handleIncomingIntent(Intent intent) {
        if (intent == null) return;
        String action = intent.getAction();
        Uri data = intent.getData();

        if (Intent.ACTION_VIEW.equals(action) && data != null
                && "canonlbp2900".equalsIgnoreCase(data.getScheme())) {
            String host = data.getQueryParameter("host");
            String rem = data.getQueryParameter("remote");
            if (rem == null || rem.trim().isEmpty()) {
                rem = data.getQueryParameter("ts");
            }
            String portStr = data.getQueryParameter("port");
            String pin = data.getQueryParameter("pin");
            int port = 16310;
            if (portStr != null) {
                try { port = Integer.parseInt(portStr.trim()); } catch (NumberFormatException ignored) {}
            }
            if (rem != null && !rem.trim().isEmpty()) {
                remoteUrl = rem.trim();
                prefs.edit().putString(KEY_TS_HOST, remoteUrl).apply();
            }
            if (host != null && !host.trim().isEmpty()) {
                serverHost = host.trim();
                serverPort = port;
                pushState("net", true, true, pin != null ? pin.trim() : "");
                if (pin != null && !pin.trim().isEmpty()) {
                    log("Получены данные QR — автопривязка...");
                    pairWithServer(host.trim(), port, pin.trim());
                }
            }
        } else if (Intent.ACTION_SEND.equals(action)) {
            Uri stream = intent.getParcelableExtra(Intent.EXTRA_STREAM);
            if (stream != null) {
                stageUriFile(stream, intent.getType());
                pushState("print", false, false, null);
            }
        }
    }

    private void openFilePicker() {
        mainHandler.post(() -> {
            Intent i = new Intent(Intent.ACTION_OPEN_DOCUMENT);
            i.addCategory(Intent.CATEGORY_OPENABLE);
            i.setType("*/*");
            i.putExtra(Intent.EXTRA_MIME_TYPES, new String[]{"application/pdf", "image/*", "text/plain"});
            startActivityForResult(i, REQ_PICK_FILE);
        });
    }

    @Override
    protected void onActivityResult(int requestCode, int resultCode, Intent data) {
        super.onActivityResult(requestCode, resultCode, data);
        if (requestCode == REQ_PICK_FILE && resultCode == RESULT_OK && data != null && data.getData() != null) {
            stageUriFile(data.getData(), getContentResolver().getType(data.getData()));
        }
    }

    private void stageUriFile(Uri uri, String fallbackMime) {
        executor.execute(() -> {
            try {
                String name = queryDisplayName(uri);
                String mime = getContentResolver().getType(uri);
                if (mime == null || mime.trim().isEmpty()) {
                    mime = fallbackMime != null ? fallbackMime : "application/octet-stream";
                }
                byte[] bytes = readUriBytes(uri);
                if (bytes.length == 0) {
                    toast("Файл пуст или недоступен");
                    return;
                }
                pendingFileName = name;
                pendingFileMime = mime;
                pendingFileBytes = bytes;
                pendingFileMeta = Math.max(1, bytes.length / 1024) + " КБ · " + mime;
                lastLog = "Выбран файл: " + name;
                pushState("print", false, false, null);
                if (isPaired()) {
                    requestCaptPreview(1, 135, false, 0);
                }
            } catch (Exception ex) {
                log("Ошибка чтения файла: " + ex.getMessage());
            }
        });
    }

    private String queryDisplayName(Uri uri) {
        try (Cursor cursor = getContentResolver().query(uri, null, null, null, null)) {
            if (cursor != null && cursor.moveToFirst()) {
                int idx = cursor.getColumnIndex(OpenableColumns.DISPLAY_NAME);
                if (idx >= 0) {
                    String n = cursor.getString(idx);
                    if (n != null && !n.trim().isEmpty()) return n;
                }
            }
        } catch (Exception ignored) {}
        String last = uri.getLastPathSegment();
        return (last != null && !last.isEmpty()) ? last : "document.pdf";
    }

    private byte[] readUriBytes(Uri uri) throws Exception {
        try (InputStream is = getContentResolver().openInputStream(uri);
             ByteArrayOutputStream out = new ByteArrayOutputStream()) {
            if (is == null) return new byte[0];
            byte[] buf = new byte[16384];
            int r;
            while ((r = is.read(buf)) != -1) out.write(buf, 0, r);
            return out.toByteArray();
        }
    }

    private Network findWifiNetwork() {
        ConnectivityManager cm = (ConnectivityManager) getSystemService(Context.CONNECTIVITY_SERVICE);
        if (cm == null) return null;
        for (Network net : cm.getAllNetworks()) {
            NetworkCapabilities caps = cm.getNetworkCapabilities(net);
            if (caps != null && caps.hasTransport(NetworkCapabilities.TRANSPORT_WIFI)) {
                return net;
            }
        }
        return null;
    }

    private boolean hasActiveVpnNetwork() {
        ConnectivityManager cm = (ConnectivityManager) getSystemService(Context.CONNECTIVITY_SERVICE);
        if (cm == null) return false;
        for (Network net : cm.getAllNetworks()) {
            NetworkCapabilities caps = cm.getNetworkCapabilities(net);
            if (caps != null && caps.hasTransport(NetworkCapabilities.TRANSPORT_VPN)) {
                return true;
            }
        }
        return false;
    }

    private static boolean isRemoteTunnelOrSpecialHost(String host) {
        if (host == null) return false;
        String h = host.trim().toLowerCase();
        return h.startsWith("http://") || h.startsWith("https://") || h.endsWith(".ts.net") || h.endsWith(".tuna.free") || h.endsWith(".2na.am") || h.endsWith(".tuna.am");
    }

    private static String buildBaseUrl(String hostOrUrl, int port) {
        String s = hostOrUrl == null ? "" : hostOrUrl.trim().replaceAll("/+$", "");
        if (s.startsWith("http://") || s.startsWith("https://")) return s;
        return "http://" + s + ":" + port;
    }

    private HttpURLConnection openConnection(String urlStr) throws Exception {
        URL url = new URL(urlStr);
        boolean useSystemRoute = "https".equalsIgnoreCase(url.getProtocol())
                || isRemoteTunnelOrSpecialHost(url.getHost())
                || hasActiveVpnNetwork();
        Network wifi = useSystemRoute ? null : findWifiNetwork();
        HttpURLConnection conn = (wifi != null)
                ? (HttpURLConnection) wifi.openConnection(url)
                : (HttpURLConnection) url.openConnection();
        conn.setConnectTimeout(4500);
        conn.setReadTimeout(20000);
        return conn;
    }

    private String httpJsonSingle(String targetHost, String method, String path, String jsonBody, boolean withAuth) throws Exception {
        String urlStr = buildBaseUrl(targetHost, serverPort) + path;
        HttpURLConnection conn = openConnection(urlStr);
        conn.setRequestMethod(method);
        conn.setRequestProperty("Accept", "application/json");
        if (withAuth && authToken != null && !authToken.isEmpty()) {
            conn.setRequestProperty("Authorization", "Bearer " + authToken);
        }
        if (jsonBody != null) {
            conn.setDoOutput(true);
            conn.setRequestProperty("Content-Type", "application/json; charset=utf-8");
            byte[] bytes = jsonBody.getBytes(StandardCharsets.UTF_8);
            try (OutputStream os = conn.getOutputStream()) {
                os.write(bytes);
            }
        }
        int code = conn.getResponseCode();
        InputStream stream = (code >= 200 && code < 300) ? conn.getInputStream() : conn.getErrorStream();
        String resp = readAllUtf8(stream);
        conn.disconnect();
        if (code < 200 || code >= 300) {
            throw new IllegalStateException("HTTP " + code + ": " + resp);
        }
        activeEndpoint = targetHost;
        return resp;
    }

    private String httpJson(String method, String path, String jsonBody, boolean withAuth) throws Exception {
        if (serverHost != null && !serverHost.trim().isEmpty()) {
            try {
                return httpJsonSingle(serverHost, method, path, jsonBody, withAuth);
            } catch (java.io.IOException primaryErr) {
                String rem = remoteUrl != null ? remoteUrl.trim() : "";
                if (!rem.isEmpty() && !rem.equalsIgnoreCase(serverHost.trim())) {
                    return httpJsonSingle(rem, method, path, jsonBody, withAuth);
                }
                throw primaryErr;
            }
        }
        return httpJsonSingle(remoteUrl, method, path, jsonBody, withAuth);
    }

    private String readAllUtf8(InputStream is) throws Exception {
        if (is == null) return "";
        ByteArrayOutputStream out = new ByteArrayOutputStream();
        byte[] buf = new byte[4096];
        int r;
        while ((r = is.read(buf)) != -1) out.write(buf, 0, r);
        return new String(out.toByteArray(), StandardCharsets.UTF_8);
    }

    private void discoverServers() {
        toast("Поиск сервера в Wi-Fi (UDP 16311)...");
        executor.execute(() -> {
            WifiManager.MulticastLock lock = null;
            try {
                WifiManager wm = (WifiManager) getApplicationContext().getSystemService(Context.WIFI_SERVICE);
                if (wm != null) {
                    lock = wm.createMulticastLock("canon_lbp2900_disc");
                    lock.acquire();
                }
                DatagramSocket sock = new DatagramSocket();
                Network wifi = findWifiNetwork();
                if (wifi != null) wifi.bindSocket(sock);
                sock.setBroadcast(true);
                sock.setSoTimeout(2500);

                JSONObject probe = new JSONObject();
                probe.put("magic", "CANON_LBP2900_DISCOVER");
                probe.put("nonce", UUID.randomUUID().toString());
                probe.put("replyPort", 0);
                byte[] payload = probe.toString().getBytes(StandardCharsets.UTF_8);
                sock.send(new DatagramPacket(payload, payload.length,
                        InetAddress.getByName("255.255.255.255"), UDP_DISCOVERY_PORT));

                byte[] buf = new byte[4096];
                DatagramPacket pkt = new DatagramPacket(buf, buf.length);
                sock.receive(pkt);
                String reply = new String(pkt.getData(), 0, pkt.getLength(), StandardCharsets.UTF_8);
                JSONObject obj = new JSONObject(reply);
                String foundIp = obj.optString("httpIp", pkt.getAddress().getHostAddress());
                int foundPort = obj.optInt("httpPort", 16310);
                String hostName = obj.optString("hostName", foundIp);
                sock.close();

                serverHost = foundIp;
                serverPort = foundPort;
                lastLog = "Найден сервер: " + hostName + " (" + foundIp + ":" + foundPort + ")";
                toast("Найден: " + hostName);
                pushState("net", true, false, null);
            } catch (Exception ex) {
                log("Сервер в Wi-Fi не ответил: " + ex.getMessage());
                toast("Сервер не найден в текущей Wi-Fi сети");
            } finally {
                if (lock != null && lock.isHeld()) {
                    try { lock.release(); } catch (Exception ignored) {}
                }
            }
        });
    }

    private void pairWithServer(String host, int port, String pin) {
        log("Привязка к " + host + "...");
        executor.execute(() -> {
            try {
                serverHost = host;
                serverPort = port;
                JSONObject req = new JSONObject();
                req.put("pin", pin);
                req.put("clientId", clientId);
                req.put("clientName", Build.MANUFACTURER + " " + Build.MODEL);
                String resp = httpJson("POST", "/api/wifi/pair", req.toString(), false);
                JSONObject obj = new JSONObject(resp);
                String token = obj.getString("token");
                String hName = obj.optString("hostName", host);
                String mac = obj.optString("macAddress", "");
                String respRem = obj.optString("remoteUrl", "");
                String effectiveRem = !respRem.trim().isEmpty()
                        ? respRem.trim()
                        : (isRemoteTunnelOrSpecialHost(host) ? host.trim() : remoteUrl);
                int rPort = obj.optInt("port", port);

                saveConnection(host, rPort, token, hName, mac, effectiveRem);
                lastHealth = "Подключён";
                lastStatusMessage = "Привязано к " + hName;
                lastLog = "Подключено: " + hName;
                toast("Подключено к " + hName);
                pushState("home", true, true, "");
                refreshStatusAndJobs(true);
            } catch (Exception ex) {
                lastHealth = "Ошибка PIN";
                lastLog = "Ошибка привязки: " + ex.getMessage();
                toast("Ошибка привязки — проверьте PIN");
                pushState(null, false, false, null);
            }
        });
    }

    private void refreshStatusAndJobs(boolean verbose) {
        if (!isPaired()) return;
        executor.execute(() -> {
            try {
                String stStr = httpJson("GET", "/api/status", null, true);
                JSONObject st = new JSONObject(stStr);
                String jobsStr = httpJson("GET", "/api/jobs", null, true);
                JSONArray jobsRaw = new JSONArray(jobsStr);

                lastHealth = st.optString("health", "Ready");
                lastStatusMessage = st.optString("message", "Готов к печати");
                pagesToday = st.optInt("pagesToday", 0);
                tonerPercent = st.optInt("tonerRemainingPercent", 100);
                tonerPages = st.optInt("tonerRemainingPages", 2000);
                lastProfileJson = st.optJSONObject("profile");
                waitingDuplex = "WaitingDuplexFlip".equalsIgnoreCase(lastHealth);

                String srvRem = st.optString("remoteUrl", "").trim();
                boolean remUpdated = false;
                if (!srvRem.isEmpty() && !srvRem.equals(remoteUrl)) {
                    remoteUrl = srvRem;
                    prefs.edit().putString(KEY_TS_HOST, remoteUrl).apply();
                    remUpdated = true;
                }

                try {
                    String histStr = httpJson("GET", "/api/history", null, true);
                    JSONObject hist = new JSONObject(histStr);
                    JSONArray recs = hist.optJSONArray("records");
                    if (recs != null) cachedHistory = recs;
                    JSONArray daily = hist.optJSONArray("daily30d");
                    if (daily != null) cachedDaily30d = daily;
                    JSONObject fc = hist.optJSONObject("forecast");
                    if (fc != null && !fc.isNull("estimatedDaysLeft")) {
                        estimatedDaysLeft = fc.optInt("estimatedDaysLeft");
                    } else {
                        estimatedDaysLeft = null;
                    }
                } catch (Exception ignored) {}

                try {
                    String verStr = httpJson("GET", "/api/app/version", null, false);
                    JSONObject ver = new JSONObject(verStr);
                    int srvCode = ver.optInt("androidVersionCode", LOCAL_VERSION_CODE);
                    boolean apkOk = ver.optBoolean("apkAvailable", false);
                    updateAvailable = apkOk && srvCode > LOCAL_VERSION_CODE;
                    latestAndroidVersionName = ver.optString("androidVersionName", "");
                    latestApkSha256 = ver.optString("apkSha256", "");
                } catch (Exception ignored) {}

                JSONArray normJobs = new JSONArray();
                for (int i = 0; i < Math.min(jobsRaw.length(), 15); i++) {
                    JSONObject j = jobsRaw.optJSONObject(i);
                    if (j == null) continue;
                    JSONObject nj = new JSONObject();
                    nj.put("id", j.opt("id"));
                    nj.put("name", j.optString("name", j.optString("documentName", "Документ")));
                    nj.put("status", j.optString("status", ""));
                    nj.put("printed", j.optInt("currentPage", j.optInt("printedPages", 0)));
                    nj.put("total", j.optInt("totalPages", 0));
                    nj.put("progress", j.optInt("progressPercent", 0));
                    normJobs.put(nj);
                }
                cachedJobs = normJobs;
                if (verbose) {
                    lastLog = "Статус обновлён (" + activeEndpoint + "): " + lastHealth;
                }
                pushState(null, false, remUpdated, null);
            } catch (Exception ex) {
                lastHealth = "Офлайн";
                if (verbose) lastLog = "Нет связи: " + ex.getMessage();
                pushState(null, false, false, null);
            }
        });
    }

    private void requestCaptPreview(int page, int threshold, boolean gridBoost, int presetIdx) {
        if (!isPaired() || pendingFileBytes == null || pendingFileBytes.length == 0) return;
        final byte[] data = pendingFileBytes;
        final String fileName = pendingFileName;
        executor.execute(() -> {
            try {
                String b64 = android.util.Base64.encodeToString(data, android.util.Base64.NO_WRAP);
                JSONObject body = new JSONObject();
                body.put("fileName", fileName);
                body.put("fileBytes", b64);
                body.put("page", Math.max(1, page));
                body.put("threshold", Math.max(40, Math.min(235, threshold)));
                body.put("gridBoost", gridBoost);
                body.put("preset", presetIdx);
                String resp = httpJson("POST", "/api/preview-capt", body.toString(), true);
                JSONObject out = new JSONObject(resp);
                out.put("fileName", fileName);
                final String jsArg = out.toString();
                mainHandler.post(() -> {
                    if (webReady && webView != null) {
                        webView.evaluateJavascript("window.renderPreview(" + jsArg + ")", null);
                    }
                });
            } catch (Exception ex) {
                try {
                    JSONObject err = new JSONObject();
                    err.put("error", "Предпросмотр недоступен: " + ex.getMessage());
                    final String jsArg = err.toString();
                    mainHandler.post(() -> {
                        if (webReady && webView != null) {
                            webView.evaluateJavascript("window.renderPreview(" + jsArg + ")", null);
                        }
                    });
                } catch (Exception ignored) {}
            }
        });
    }

    private void uploadAndPrint(int copies, String pageRanges, int presetIdx, boolean duplex, boolean tonerSave, int threshold, int nUp) {
        if (!isPaired()) {
            toast("Сначала подключитесь к серверу на вкладке Сеть");
            pushState("net", false, false, null);
            return;
        }
        if (pendingFileBytes == null || pendingFileBytes.length == 0) {
            toast("Выберите PDF или изображение");
            openFilePicker();
            return;
        }
        int safeCopies = Math.max(1, Math.min(99, copies));
        log("Отправка '" + pendingFileName + "' на печать...");
        toast("Отправка задания...");
        executor.execute(() -> {
            try {
                JSONObject meta = new JSONObject();
                meta.put("jobName", pendingFileName);
                meta.put("fileName", pendingFileName);
                meta.put("contentType", pendingFileMime);
                meta.put("media", "iso_a4_210x297mm");
                meta.put("copies", safeCopies);
                if (pageRanges != null && !pageRanges.trim().isEmpty()) meta.put("pageRanges", pageRanges.trim());
                meta.put("sourceHost", Build.MODEL + " (Android)");
                if (lastProfileJson != null) {
                    JSONObject prof = new JSONObject(lastProfileJson.toString());
                    prof.put("preset", presetIdx);
                    prof.put("manualDuplex", duplex);
                    prof.put("tonerSave", tonerSave);
                    prof.put("threshold", Math.max(40, Math.min(235, threshold)));
                    prof.put("nUp", (nUp == 2 || nUp == 4) ? nUp : 1);
                    meta.put("profile", prof);
                }

                String boundary = "----CanonLbp2900Boundary" + System.currentTimeMillis();
                HttpURLConnection conn;
                if (serverHost != null && !serverHost.trim().isEmpty()) {
                    try {
                        conn = openMultipartUpload(serverHost, boundary, meta);
                    } catch (java.io.IOException primaryErr) {
                        String rem = remoteUrl != null ? remoteUrl.trim() : "";
                        if (!rem.isEmpty() && !rem.equalsIgnoreCase(serverHost.trim())) {
                            conn = openMultipartUpload(rem, boundary, meta);
                        } else {
                            throw primaryErr;
                        }
                    }
                } else {
                    conn = openMultipartUpload(remoteUrl, boundary, meta);
                }

                int code = conn.getResponseCode();
                String resp = readAllUtf8((code >= 200 && code < 300) ? conn.getInputStream() : conn.getErrorStream());
                conn.disconnect();
                if (code < 200 || code >= 300) {
                    throw new IllegalStateException("HTTP " + code + ": " + resp);
                }
                lastLog = "Отправлено в очередь: " + pendingFileName;
                toast("Отправлено в печать");
                pushState("queue", false, false, null);
                refreshStatusAndJobs(false);
            } catch (Exception ex) {
                log("Ошибка отправки: " + ex.getMessage());
                toast("Ошибка отправки печати");
            }
        });
    }

    private HttpURLConnection openMultipartUpload(String targetHost, String boundary, JSONObject meta) throws Exception {
        HttpURLConnection conn = openConnection(buildBaseUrl(targetHost, serverPort) + "/api/remote/jobs");
        conn.setRequestMethod("POST");
        conn.setDoOutput(true);
        conn.setRequestProperty("Authorization", "Bearer " + authToken);
        conn.setRequestProperty("Content-Type", "multipart/form-data; boundary=" + boundary);
        try (DataOutputStream dos = new DataOutputStream(conn.getOutputStream())) {
            dos.writeBytes("--" + boundary + "\r\n");
            dos.write(("Content-Disposition: form-data; name=\"metadata\"\r\nContent-Type: application/json; charset=utf-8\r\n\r\n")
                    .getBytes(StandardCharsets.UTF_8));
            dos.write(meta.toString().getBytes(StandardCharsets.UTF_8));
            dos.writeBytes("\r\n--" + boundary + "\r\n");
            dos.write(("Content-Disposition: form-data; name=\"file\"; filename=\"" + pendingFileName.replace("\"", "_") + "\"\r\n")
                    .getBytes(StandardCharsets.UTF_8));
            dos.write(("Content-Type: " + pendingFileMime + "\r\n\r\n").getBytes(StandardCharsets.UTF_8));
            dos.write(pendingFileBytes);
            dos.writeBytes("\r\n--" + boundary + "--\r\n");
            dos.flush();
        }
        activeEndpoint = targetHost;
        return conn;
    }

    private void sendTestPage() {
        if (!isPaired()) { toast("Сначала подключитесь к серверу"); return; }
        executor.execute(() -> {
            try {
                httpJson("POST", "/api/testpage", "{}", true);
                toast("Пробная страница отправлена");
                refreshStatusAndJobs(false);
            } catch (Exception ex) {
                log("Ошибка пробной страницы: " + ex.getMessage());
            }
        });
    }

    private void continueDuplex() {
        if (!isPaired()) return;
        executor.execute(() -> {
            try {
                httpJson("POST", "/api/duplex/continue", "{}", true);
                toast("Продолжение 2-сторонней печати");
                refreshStatusAndJobs(false);
            } catch (Exception ex) {
                log("Ошибка дуплекса: " + ex.getMessage());
            }
        });
    }

    private void cancelJob(String jobId) {
        if (!isPaired() || jobId == null || jobId.isEmpty()) return;
        executor.execute(() -> {
            try {
                httpJson("POST", "/api/jobs/" + jobId + "/cancel", "{}", true);
                toast("Задание отменено");
                refreshStatusAndJobs(false);
            } catch (Exception ex) {
                log("Ошибка отмены: " + ex.getMessage());
            }
        });
    }

    private void postUpdateProgress(int percent, String statusText, boolean busy) {
        mainHandler.post(() -> {
            if (!webReady || webView == null) return;
            try {
                JSONObject o = new JSONObject();
                o.put("percent", Math.max(0, Math.min(100, percent)));
                o.put("text", statusText);
                o.put("busy", busy);
                webView.evaluateJavascript("window.renderUpdateProgress && window.renderUpdateProgress(" + o.toString() + ")", null);
            } catch (Exception ignored) {}
        });
    }

    private void startInAppApkUpdate() {
        if (updateDownloading) return;
        updateDownloading = true;
        postUpdateProgress(2, "Подключение к серверу...", true);
        executor.execute(() -> {
            try {
                String primary = (serverHost != null && !serverHost.trim().isEmpty()) ? serverHost.trim() : "";
                String fallback = (remoteUrl != null && !remoteUrl.trim().isEmpty()) ? remoteUrl.trim() : "";
                java.io.File outDir = new java.io.File(getCacheDir(), ApkFileProvider.UPDATE_DIR);
                if (!outDir.exists()) outDir.mkdirs();
                java.io.File outFile = new java.io.File(outDir, ApkFileProvider.UPDATE_FILE);

                HttpURLConnection conn;
                if (!primary.isEmpty()) {
                    try {
                        conn = openConnection(buildBaseUrl(primary, serverPort) + "/download/android.apk");
                        conn.setRequestMethod("GET");
                        if (conn.getResponseCode() < 200 || conn.getResponseCode() >= 300) {
                            conn.disconnect();
                            throw new java.io.IOException("HTTP " + conn.getResponseCode());
                        }
                    } catch (java.io.IOException e) {
                        if (!fallback.isEmpty() && !fallback.equalsIgnoreCase(primary)) {
                            conn = openConnection(buildBaseUrl(fallback, serverPort) + "/download/android.apk");
                            conn.setRequestMethod("GET");
                        } else {
                            throw e;
                        }
                    }
                } else {
                    conn = openConnection(buildBaseUrl(fallback, serverPort) + "/download/android.apk");
                    conn.setRequestMethod("GET");
                }

                int code = conn.getResponseCode();
                if (code < 200 || code >= 300) {
                    conn.disconnect();
                    throw new IllegalStateException("HTTP " + code);
                }
                int totalLen = conn.getContentLength();
                java.security.MessageDigest md = java.security.MessageDigest.getInstance("SHA-256");
                try (InputStream is = conn.getInputStream();
                     java.io.FileOutputStream fos = new java.io.FileOutputStream(outFile)) {
                    byte[] buf = new byte[8192];
                    long readTotal = 0;
                    int r;
                    int lastPct = 2;
                    while ((r = is.read(buf)) != -1) {
                        fos.write(buf, 0, r);
                        md.update(buf, 0, r);
                        readTotal += r;
                        if (totalLen > 0) {
                            int pct = (int) Math.min(95, (readTotal * 95L) / totalLen);
                            if (pct >= lastPct + 3) {
                                lastPct = pct;
                                postUpdateProgress(pct, "Скачивание APK: " + pct + "%", true);
                            }
                        }
                    }
                }
                conn.disconnect();

                if (outFile.length() < 4096) {
                    throw new IllegalStateException("Скачанный APK повреждён");
                }

                if (latestApkSha256 != null && !latestApkSha256.trim().isEmpty()) {
                    postUpdateProgress(97, "Проверка SHA-256...", true);
                    byte[] digest = md.digest();
                    StringBuilder hex = new StringBuilder();
                    for (byte b : digest) hex.append(String.format("%02x", b));
                    if (!hex.toString().equalsIgnoreCase(latestApkSha256.trim())) {
                        outFile.delete();
                        throw new IllegalStateException("Не совпала контрольная сумма SHA-256");
                    }
                }

                postUpdateProgress(100, "Готово — открываем установщик Android...", false);
                mainHandler.post(this::launchApkInstaller);
            } catch (Exception ex) {
                postUpdateProgress(0, "Ошибка: " + ex.getMessage(), false);
                toast("Ошибка скачивания обновления");
            } finally {
                updateDownloading = false;
            }
        });
    }

    private void launchApkInstaller() {
        try {
            if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.O && !getPackageManager().canRequestPackageInstalls()) {
                pendingInstallAfterPermission = true;
                toast("Разрешите установку обновлений для Canon LBP2900");
                Intent perm = new Intent(android.provider.Settings.ACTION_MANAGE_UNKNOWN_APP_SOURCES,
                        Uri.parse("package:" + getPackageName()));
                startActivityForResult(perm, REQ_INSTALL_PACKAGES);
                return;
            }
            Intent install = new Intent(Intent.ACTION_VIEW);
            install.setDataAndType(ApkFileProvider.UPDATE_URI, "application/vnd.android.package-archive");
            install.addFlags(Intent.FLAG_GRANT_READ_URI_PERMISSION | Intent.FLAG_ACTIVITY_NEW_TASK);
            startActivity(install);
        } catch (Exception ex) {
            postUpdateProgress(0, "Не удалось открыть установщик: " + ex.getMessage(), false);
            toast("Откройте скачанный APK вручную");
        }
    }

    private void sendWol() {
        if (serverMac == null || serverMac.trim().isEmpty()) {
            toast("MAC-адрес сервера пока неизвестен");
            return;
        }
        executor.execute(() -> {
            try {
                String clean = serverMac.replaceAll("[^0-9A-Fa-f]", "");
                if (clean.length() != 12) throw new IllegalArgumentException("Неверный MAC");
                byte[] macBytes = new byte[6];
                for (int i = 0; i < 6; i++) {
                    macBytes[i] = (byte) Integer.parseInt(clean.substring(i * 2, i * 2 + 2), 16);
                }
                byte[] magic = new byte[102];
                for (int i = 0; i < 6; i++) magic[i] = (byte) 0xFF;
                for (int i = 6; i < 102; i += 6) System.arraycopy(macBytes, 0, magic, i, 6);
                DatagramSocket sock = new DatagramSocket();
                Network wifi = findWifiNetwork();
                if (wifi != null) wifi.bindSocket(sock);
                sock.setBroadcast(true);
                sock.send(new DatagramPacket(magic, magic.length, InetAddress.getByName("255.255.255.255"), 9));
                sock.close();
                toast("Magic Packet отправлен на " + serverMac);
            } catch (Exception ex) {
                log("Ошибка WoL: " + ex.getMessage());
            }
        });
    }
}
