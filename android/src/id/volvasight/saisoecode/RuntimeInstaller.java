package id.volvasight.saisoecode;

import android.content.Context;
import android.content.res.AssetManager;
import android.system.Os;
import android.system.OsConstants;
import android.util.Log;

import java.io.BufferedReader;
import java.io.File;
import java.io.FileOutputStream;
import java.io.FileReader;
import java.io.FileWriter;
import java.io.IOException;
import java.io.InputStream;

/**
 * Bootstraps the Bionic runtime directory tree, symlinks packaged ARM64 Rust binaries
 * into $PREFIX/bin, and unpacks version-stamped web assets.
 */
public final class RuntimeInstaller {
    private static final String TAG = "SaisoeInstaller";
    private static final String WEB_ASSET_ROOT = "web";
    private static final String STAMP_VERSION = "1.4.33";

    private RuntimeInstaller() {}

    public static File prefixDir(Context ctx) {
        return new File(ctx.getFilesDir(), "usr");
    }

    public static File dataDir(Context ctx) {
        return new File(ctx.getFilesDir(), "data");
    }

    public static File webDir(Context ctx) {
        return new File(ctx.getFilesDir(), "web");
    }

    public static void ensureInstalled(Context ctx) throws IOException {
        File prefix = prefixDir(ctx);
        File data = dataDir(ctx);
        File web = webDir(ctx);

        String[] dirs = {
                "bin", "lib", "etc", "glibc/etc", "share", "tmp", "home",
                "home/.config", "home/.local/share", "home/.cache",
                "var/lib/saisoe-pkg", "var/cache/saisoe-pkg"
        };
        for (String d : dirs) {
            File f = new File(prefix, d);
            if (!f.exists() && !f.mkdirs()) {
                Log.w(TAG, "Could not create dir: " + f);
            }
        }
        if (!data.exists()) {
            data.mkdirs();
        }
        File updatesDir = new File(data, "updates");
        if (!updatesDir.exists()) {
            updatesDir.mkdirs();
        }

        // Link nativeLibraryDir binaries into $PREFIX/bin for multicall CLI & ACP MCP server.
        File nativeDir = new File(ctx.getApplicationInfo().nativeLibraryDir);
        File binDir = new File(prefix, "bin");
        linkBinary(new File(nativeDir, "libsaisoe_box.so"), new File(binDir, "saisoe-box"));
        linkBinary(new File(nativeDir, "libsaisoe_box.so"), new File(binDir, "pkg"));
        linkBinary(new File(nativeDir, "libsaisoe_box.so"), new File(binDir, "saisoe"));
        linkBinary(new File(nativeDir, "libsaisoe_ctl.so"), new File(binDir, "saisoe-ctl"));

        // Ensure $PREFIX/bin/sh exists for Termux wrapper scripts until Termux dash is installed.
        File shLink = new File(binDir, "sh");
        File sysSh = new File("/system/bin/sh");
        if (!shLink.exists() && !isSymlink(shLink) && sysSh.exists()) {
            linkBinary(sysSh, shLink);
        }

        // Preserve newer Web Hot-OTA bundle applied on top of this exact APK base version.
        String expectedStamp = STAMP_VERSION + "-" + ctx.getApplicationInfo().packageName;
        File stampFile = new File(web, ".version");
        File indexFile = new File(web, "index.html");
        File otaMeta = new File(web, ".ota_meta");
        boolean keepOtaWeb = false;
        if (indexFile.exists() && otaMeta.exists()) {
            String baseAppVer = readOtaMetaValue(otaMeta, "base_app_version");
            String otaWebVer = readOtaMetaValue(otaMeta, "web_version");
            if (STAMP_VERSION.equals(baseAppVer)
                    && otaWebVer != null
                    && compareSemver(otaWebVer, STAMP_VERSION) > 0) {
                keepOtaWeb = true;
                Log.i(TAG, "Preserving Web Hot-OTA v" + otaWebVer + " on base v" + STAMP_VERSION);
            }
        }

        if (!keepOtaWeb && (!isStampValid(stampFile, expectedStamp) || !indexFile.exists())) {
            if (web.exists()) {
                deleteRecursive(web);
            }
            File backupWeb = new File(ctx.getFilesDir(), "web.backup");
            if (backupWeb.exists()) {
                deleteRecursive(backupWeb);
            }
            web.mkdirs();
            copyAssetDir(ctx.getAssets(), WEB_ASSET_ROOT, web);
            try (FileWriter fw = new FileWriter(stampFile)) {
                fw.write(expectedStamp);
            }
        }

        NetworkConfigWriter.write(ctx);
    }

    private static String readOtaMetaValue(File metaFile, String key) {
        String prefix = key + "=";
        try (BufferedReader br = new BufferedReader(new FileReader(metaFile))) {
            String line;
            while ((line = br.readLine()) != null) {
                if (line.startsWith(prefix)) {
                    return line.substring(prefix.length()).trim();
                }
            }
        } catch (Exception ignored) {
        }
        return null;
    }

    static int compareSemver(String a, String b) {
        int[] pa = parseSemverParts(a);
        int[] pb = parseSemverParts(b);
        for (int i = 0; i < 3; i++) {
            if (pa[i] != pb[i]) {
                return Integer.compare(pa[i], pb[i]);
            }
        }
        return 0;
    }

    private static int[] parseSemverParts(String raw) {
        int[] parts = {0, 0, 0};
        if (raw == null) return parts;
        String clean = raw.trim();
        if (clean.startsWith("v") || clean.startsWith("V")) {
            clean = clean.substring(1);
        }
        int cut = clean.indexOf('-');
        if (cut >= 0) clean = clean.substring(0, cut);
        cut = clean.indexOf('+');
        if (cut >= 0) clean = clean.substring(0, cut);
        String[] segs = clean.split("\\.");
        for (int i = 0; i < Math.min(3, segs.length); i++) {
            try {
                parts[i] = Integer.parseInt(segs[i].trim());
            } catch (NumberFormatException ignored) {
                parts[i] = 0;
            }
        }
        return parts;
    }

    private static void linkBinary(File target, File link) {
        if (!target.exists()) {
            Log.w(TAG, "Packaged binary missing: " + target);
            return;
        }
        try {
            if (link.exists() || isSymlink(link)) {
                try {
                    String current = Os.readlink(link.getAbsolutePath());
                    if (target.getAbsolutePath().equals(current)) {
                        return;
                    }
                } catch (Exception ignored) {
                }
                link.delete();
            }
            Os.symlink(target.getAbsolutePath(), link.getAbsolutePath());
        } catch (Exception e) {
            Log.w(TAG, "Failed symlink " + link + " -> " + target + ": " + e.getMessage());
        }
    }

    private static boolean isSymlink(File file) {
        try {
            // lstat also recognises dangling links, which every APK update leaves behind
            // because nativeLibraryDir moves.
            return OsConstants.S_ISLNK(Os.lstat(file.getAbsolutePath()).st_mode);
        } catch (Exception e) {
            return false;
        }
    }

    private static boolean isStampValid(File stampFile, String expected) {
        if (!stampFile.exists()) return false;
        try (BufferedReader br = new BufferedReader(new FileReader(stampFile))) {
            String line = br.readLine();
            return expected.equals(line != null ? line.trim() : "");
        } catch (Exception e) {
            return false;
        }
    }

    private static void copyAssetDir(AssetManager assets, String assetPath, File outDir) throws IOException {
        String[] entries = assets.list(assetPath);
        if (entries == null || entries.length == 0) {
            copyAssetFile(assets, assetPath, outDir);
            return;
        }
        if (!outDir.exists()) {
            outDir.mkdirs();
        }
        for (String name : entries) {
            String childAsset = assetPath + "/" + name;
            File childOut = new File(outDir, name);
            String[] grandChildren = assets.list(childAsset);
            if (grandChildren != null && grandChildren.length > 0) {
                copyAssetDir(assets, childAsset, childOut);
            } else {
                copyAssetFile(assets, childAsset, childOut);
            }
        }
    }

    private static void copyAssetFile(AssetManager assets, String assetPath, File outFile) throws IOException {
        File parent = outFile.getParentFile();
        if (parent != null && !parent.exists()) {
            parent.mkdirs();
        }
        try (InputStream in = assets.open(assetPath);
             FileOutputStream out = new FileOutputStream(outFile)) {
            byte[] buf = new byte[16384];
            int n;
            while ((n = in.read(buf)) >= 0) {
                out.write(buf, 0, n);
            }
        }
    }

    private static void deleteRecursive(File f) {
        if (f.isDirectory()) {
            File[] kids = f.listFiles();
            if (kids != null) {
                for (File k : kids) {
                    deleteRecursive(k);
                }
            }
        }
        f.delete();
    }
}
