package com.openhorizonlabs.hiphi.dj

import android.content.Context
import android.security.keystore.KeyGenParameterSpec
import android.security.keystore.KeyProperties
import android.util.Base64
import java.io.IOException
import java.security.KeyStore
import javax.crypto.Cipher
import javax.crypto.KeyGenerator
import javax.crypto.SecretKey
import javax.crypto.spec.GCMParameterSpec

/** One key per installation. The settings name is authenticated so entries can't be swapped. */
class Vault(context: Context) {
    private val preferences = context.getSharedPreferences("sealed", Context.MODE_PRIVATE)
    private val key by lazy {
        val store = KeyStore.getInstance("AndroidKeyStore").apply { load(null) }
        store.getKey(ALIAS, null) as? SecretKey ?: KeyGenerator.getInstance(
            KeyProperties.KEY_ALGORITHM_AES, "AndroidKeyStore",
        ).run {
            init(KeyGenParameterSpec.Builder(ALIAS, KeyProperties.PURPOSE_ENCRYPT or KeyProperties.PURPOSE_DECRYPT)
                .setBlockModes(KeyProperties.BLOCK_MODE_GCM)
                .setEncryptionPaddings(KeyProperties.ENCRYPTION_PADDING_NONE)
                .setKeySize(256).build())
            generateKey()
        }
    }

    @Synchronized fun read(key: String): String? {
        val encoded = preferences.getString(key, null) ?: return null
        val sealed = Base64.decode(encoded, Base64.NO_WRAP)
        if (sealed.size < IV_BYTES + 16) throw IOException("Damaged private settings.")
        val cipher = Cipher.getInstance(CIPHER)
        cipher.init(Cipher.DECRYPT_MODE, this.key, GCMParameterSpec(128, sealed, 0, IV_BYTES))
        cipher.updateAAD(key.toByteArray())
        return cipher.doFinal(sealed, IV_BYTES, sealed.size - IV_BYTES).decodeToString()
    }

    @Synchronized fun save(key: String, value: String?) {
        val editor = preferences.edit()
        if (value == null) editor.remove(key) else {
            val cipher = Cipher.getInstance(CIPHER)
            cipher.init(Cipher.ENCRYPT_MODE, this.key)
            cipher.updateAAD(key.toByteArray())
            val sealed = cipher.iv + cipher.doFinal(value.toByteArray())
            editor.putString(key, Base64.encodeToString(sealed, Base64.NO_WRAP))
        }
        if (!editor.commit()) throw IOException("Couldn't save private settings. Check device storage.")
    }

    private companion object {
        const val ALIAS = "hiphi.dj.v1"
        const val CIPHER = "AES/GCM/NoPadding"
        const val IV_BYTES = 12
    }
}
