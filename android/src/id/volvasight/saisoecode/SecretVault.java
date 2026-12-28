package id.volvasight.saisoecode;

import android.content.Context;
import android.content.SharedPreferences;
import android.security.keystore.KeyGenParameterSpec;
import android.security.keystore.KeyProperties;
import android.util.Base64;

import java.nio.charset.StandardCharsets;
import java.security.KeyStore;
import java.util.HashMap;
import java.util.Map;

import javax.crypto.Cipher;
import javax.crypto.KeyGenerator;
import javax.crypto.SecretKey;
import javax.crypto.spec.GCMParameterSpec;

/**
 * Encrypts BYOK API keys using AndroidKeyStore AES-256-GCM.
 * Plaintext secrets are decrypted strictly in memory when spawning saisoe-daemon.
 */
public final class SecretVault {
    private static final String KEYSTORE_PROVIDER = "AndroidKeyStore";
    private static final String KEY_ALIAS = "saisoe_secret_vault_v1";
    private static final String PREFS_NAME = "saisoe_secrets_enc";
    private static final String TRANSFORMATION = "AES/GCM/NoPadding";
    private static final int GCM_TAG_BITS = 128;

    private final SharedPreferences prefs;

    public SecretVault(Context context) {
        this.prefs = context.getSharedPreferences(PREFS_NAME, Context.MODE_PRIVATE);
    }

    private SecretKey getOrCreateKey() throws Exception {
        KeyStore ks = KeyStore.getInstance(KEYSTORE_PROVIDER);
        ks.load(null);
        KeyStore.Entry entry = ks.getEntry(KEY_ALIAS, null);
        if (entry instanceof KeyStore.SecretKeyEntry) {
            return ((KeyStore.SecretKeyEntry) entry).getSecretKey();
        }
        KeyGenerator kg = KeyGenerator.getInstance(KeyProperties.KEY_ALGORITHM_AES, KEYSTORE_PROVIDER);
        KeyGenParameterSpec spec = new KeyGenParameterSpec.Builder(
                KEY_ALIAS,
                KeyProperties.PURPOSE_ENCRYPT | KeyProperties.PURPOSE_DECRYPT
        )
                .setBlockModes(KeyProperties.BLOCK_MODE_GCM)
                .setEncryptionPaddings(KeyProperties.ENCRYPTION_PADDING_NONE)
                .setKeySize(256)
                .build();
        kg.init(spec);
        return kg.generateKey();
    }

    public synchronized boolean save(String key, String value) {
        if (key == null || key.trim().isEmpty()) {
            return false;
        }
        if (value == null || value.trim().isEmpty()) {
            return delete(key);
        }
        try {
            SecretKey sk = getOrCreateKey();
            Cipher cipher = Cipher.getInstance(TRANSFORMATION);
            cipher.init(Cipher.ENCRYPT_MODE, sk);
            byte[] iv = cipher.getIV();
            byte[] ct = cipher.doFinal(value.trim().getBytes(StandardCharsets.UTF_8));
            String encoded = Base64.encodeToString(iv, Base64.NO_WRAP)
                    + ":"
                    + Base64.encodeToString(ct, Base64.NO_WRAP);
            prefs.edit().putString(key.trim(), encoded).apply();
            return true;
        } catch (Exception e) {
            return false;
        }
    }

    public synchronized boolean delete(String key) {
        if (key == null || key.trim().isEmpty()) {
            return false;
        }
        prefs.edit().remove(key.trim()).apply();
        return true;
    }

    public synchronized Map<String, String> loadAll() {
        Map<String, String> out = new HashMap<>();
        try {
            SecretKey sk = getOrCreateKey();
            for (Map.Entry<String, ?> entry : prefs.getAll().entrySet()) {
                Object raw = entry.getValue();
                if (!(raw instanceof String)) {
                    continue;
                }
                String[] parts = ((String) raw).split(":", 2);
                if (parts.length != 2) {
                    continue;
                }
                byte[] iv = Base64.decode(parts[0], Base64.NO_WRAP);
                byte[] ct = Base64.decode(parts[1], Base64.NO_WRAP);
                Cipher cipher = Cipher.getInstance(TRANSFORMATION);
                cipher.init(Cipher.DECRYPT_MODE, sk, new GCMParameterSpec(GCM_TAG_BITS, iv));
                byte[] pt = cipher.doFinal(ct);
                out.put(entry.getKey(), new String(pt, StandardCharsets.UTF_8));
            }
        } catch (Exception ignored) {
            // Return whatever decrypted cleanly
        }
        return out;
    }
}
