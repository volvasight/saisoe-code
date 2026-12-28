package id.volvasight.saisoecode;

import android.content.ContentProvider;
import android.content.ContentValues;
import android.content.Context;
import android.database.Cursor;
import android.database.MatrixCursor;
import android.net.Uri;
import android.os.ParcelFileDescriptor;
import android.provider.OpenableColumns;

import java.io.File;
import java.io.FileNotFoundException;
import java.io.IOException;
import java.util.List;

/**
 * Pure-platform ContentProvider exposing verified OTA APK downloads strictly from
 * files/data/updates/ to Android's PackageInstaller without AndroidX dependencies.
 */
public final class ApkFileProvider extends ContentProvider {
    private static final String APK_MIME = "application/vnd.android.package-archive";
    private static final String[] DEFAULT_PROJECTION = {
            OpenableColumns.DISPLAY_NAME,
            OpenableColumns.SIZE
    };

    @Override
    public boolean onCreate() {
        return true;
    }

    static File resolveSafeApk(Context ctx, String fileName) {
        if (ctx == null || fileName == null) return null;
        if (fileName.isEmpty() || fileName.contains("/") || fileName.contains("\\") || fileName.contains("..")) {
            return null;
        }
        if (!fileName.toLowerCase().endsWith(".apk")) {
            return null;
        }
        File baseDir = new File(RuntimeInstaller.dataDir(ctx), "updates");
        File target = new File(baseDir, fileName);
        try {
            String baseCanonical = baseDir.getCanonicalPath();
            String targetCanonical = target.getCanonicalPath();
            if (!targetCanonical.startsWith(baseCanonical + File.separator)) {
                return null;
            }
            if (!target.isFile()) {
                return null;
            }
            return target;
        } catch (IOException e) {
            return null;
        }
    }

    private File resolveFromUri(Uri uri) {
        Context ctx = getContext();
        if (ctx == null || uri == null) return null;
        List<String> segs = uri.getPathSegments();
        if (segs == null || segs.size() != 1) {
            return null;
        }
        return resolveSafeApk(ctx, segs.get(0));
    }

    @Override
    public Cursor query(Uri uri, String[] projection, String selection, String[] selectionArgs, String sortOrder) {
        File file = resolveFromUri(uri);
        if (file == null) return null;
        String[] cols = (projection != null && projection.length > 0) ? projection : DEFAULT_PROJECTION;
        MatrixCursor cursor = new MatrixCursor(cols, 1);
        Object[] row = new Object[cols.length];
        for (int i = 0; i < cols.length; i++) {
            String col = cols[i];
            if (OpenableColumns.DISPLAY_NAME.equals(col)) {
                row[i] = file.getName();
            } else if (OpenableColumns.SIZE.equals(col)) {
                row[i] = file.length();
            } else {
                row[i] = null;
            }
        }
        cursor.addRow(row);
        return cursor;
    }

    @Override
    public String getType(Uri uri) {
        return resolveFromUri(uri) != null ? APK_MIME : null;
    }

    @Override
    public ParcelFileDescriptor openFile(Uri uri, String mode) throws FileNotFoundException {
        if (mode != null && (mode.contains("w") || mode.contains("t") || mode.contains("a"))) {
            throw new SecurityException("ApkFileProvider is read-only");
        }
        File file = resolveFromUri(uri);
        if (file == null) {
            throw new FileNotFoundException("APK not found for URI: " + uri);
        }
        return ParcelFileDescriptor.open(file, ParcelFileDescriptor.MODE_READ_ONLY);
    }

    @Override
    public Uri insert(Uri uri, ContentValues values) {
        throw new UnsupportedOperationException("ApkFileProvider is read-only");
    }

    @Override
    public int delete(Uri uri, String selection, String[] selectionArgs) {
        throw new UnsupportedOperationException("ApkFileProvider is read-only");
    }

    @Override
    public int update(Uri uri, ContentValues values, String selection, String[] selectionArgs) {
        throw new UnsupportedOperationException("ApkFileProvider is read-only");
    }
}
