package expo.modules.flobubble

import android.security.keystore.KeyGenParameterSpec
import android.security.keystore.KeyProperties
import android.util.Base64
import java.security.KeyStore
import javax.crypto.Cipher
import javax.crypto.KeyGenerator
import javax.crypto.SecretKey
import javax.crypto.spec.GCMParameterSpec

/**
 * Keeps the paired device token encrypted at rest: AES-256-GCM with a key that lives in the Android
 * Keystore (hardware-backed where the phone has it) and never leaves it. The bubble's preferences
 * file then holds only ciphertext, so a copy of the file (a backup, a rooted phone's file browser)
 * is useless without this phone's Keystore.
 */
internal object FloVault {
  private const val STORE = "AndroidKeyStore"
  private const val ALIAS = "flo_bubble_token_v1"
  private const val IV_BYTES = 12

  private fun key(): SecretKey {
    val ks = KeyStore.getInstance(STORE).apply { load(null) }
    (ks.getKey(ALIAS, null) as? SecretKey)?.let { return it }
    val spec = KeyGenParameterSpec.Builder(ALIAS, KeyProperties.PURPOSE_ENCRYPT or KeyProperties.PURPOSE_DECRYPT)
      .setBlockModes(KeyProperties.BLOCK_MODE_GCM)
      .setEncryptionPaddings(KeyProperties.ENCRYPTION_PADDING_NONE)
      .setKeySize(256)
      .build()
    return KeyGenerator.getInstance(KeyProperties.KEY_ALGORITHM_AES, STORE).apply { init(spec) }.generateKey()
  }

  /** base64(iv + ciphertext), or null when this phone's Keystore can't be used. */
  fun seal(plain: String): String? = runCatching {
    val c = Cipher.getInstance("AES/GCM/NoPadding")
    c.init(Cipher.ENCRYPT_MODE, key())
    Base64.encodeToString(c.iv + c.doFinal(plain.toByteArray(Charsets.UTF_8)), Base64.NO_WRAP)
  }.getOrNull()

  /** Null when [sealed] isn't ours or the key is gone (the app's data was restored on another phone). */
  fun open(sealed: String): String? = runCatching {
    val raw = Base64.decode(sealed, Base64.NO_WRAP)
    val c = Cipher.getInstance("AES/GCM/NoPadding")
    c.init(Cipher.DECRYPT_MODE, key(), GCMParameterSpec(128, raw, 0, IV_BYTES))
    String(c.doFinal(raw, IV_BYTES, raw.size - IV_BYTES), Charsets.UTF_8)
  }.getOrNull()
}
