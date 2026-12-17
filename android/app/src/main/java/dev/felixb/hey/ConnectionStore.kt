package dev.felixb.hey

import android.content.Context
import android.security.keystore.KeyGenParameterSpec
import android.security.keystore.KeyProperties
import android.util.Base64
import java.security.KeyStore
import javax.crypto.Cipher
import javax.crypto.KeyGenerator
import javax.crypto.SecretKey
import javax.crypto.spec.GCMParameterSpec
import org.json.JSONObject

internal class ConnectionStore(context: Context) {
    private val prefs = context.getSharedPreferences("connection", Context.MODE_PRIVATE)

    fun read(): Connection? {
        val host = prefs.getString("host", null) ?: return null
        val iv = decode(prefs.getString("iv", null) ?: return null)
        val credentials = prefs.getString("credentials", null)
        val encrypted = decode(credentials ?: prefs.getString("token", null) ?: return null)
        val cipher = Cipher.getInstance("AES/GCM/NoPadding")
        cipher.init(Cipher.DECRYPT_MODE, key(), GCMParameterSpec(128, iv))
        cipher.updateAAD(host.encodeToByteArray())
        val plaintext = cipher.doFinal(encrypted).decodeToString()
        if (credentials == null) return Connection.read(host, plaintext) // Existing token-only installation.
        val saved = JSONObject(plaintext)
        return Connection.read(host, saved.getString("token"), saved.optString("clientId"), saved.optString("clientSecret"))
    }

    fun save(connection: Connection) {
        val host = connection.url.toString()
        val cipher = Cipher.getInstance("AES/GCM/NoPadding")
        cipher.init(Cipher.ENCRYPT_MODE, key())
        cipher.updateAAD(host.encodeToByteArray())
        val payload = JSONObject().put("token", connection.token)
        connection.access?.let { payload.put("clientId", it.clientId).put("clientSecret", it.clientSecret) }
        val credentials = cipher.doFinal(payload.toString().encodeToByteArray())
        prefs.edit().putString("host", host).putString("iv", encode(cipher.iv))
            .putString("credentials", encode(credentials)).remove("token").apply()
    }

    fun clear() { prefs.edit().clear().apply() }

    private fun key(): SecretKey {
        val store = KeyStore.getInstance("AndroidKeyStore").apply { load(null) }
        (store.getKey(ALIAS, null) as? SecretKey)?.let { return it }
        return KeyGenerator.getInstance(KeyProperties.KEY_ALGORITHM_AES, "AndroidKeyStore").run {
            init(KeyGenParameterSpec.Builder(ALIAS, KeyProperties.PURPOSE_ENCRYPT or KeyProperties.PURPOSE_DECRYPT)
                .setBlockModes(KeyProperties.BLOCK_MODE_GCM)
                .setEncryptionPaddings(KeyProperties.ENCRYPTION_PADDING_NONE)
                .build())
            generateKey()
        }
    }

    private fun decode(text: String) = Base64.decode(text, Base64.NO_WRAP)
    private fun encode(bytes: ByteArray) = Base64.encodeToString(bytes, Base64.NO_WRAP)

    private companion object { const val ALIAS = "hey.connection.v1" }
}
