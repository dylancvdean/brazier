package ai.brazier.mobile

import android.content.Context
import androidx.annotation.Keep
import com.facebook.react.ReactPackage
import com.facebook.react.bridge.Arguments
import com.facebook.react.bridge.NativeModule
import com.facebook.react.bridge.Promise
import com.facebook.react.bridge.ReactApplicationContext
import com.facebook.react.bridge.ReactContextBaseJavaModule
import com.facebook.react.bridge.ReactMethod
import com.facebook.react.modules.network.OkHttpClientFactory
import com.facebook.react.modules.network.OkHttpClientProvider
import com.facebook.react.uimanager.ViewManager
import java.io.IOException
import java.net.Socket
import java.security.KeyStore
import java.security.MessageDigest
import java.security.cert.CertificateException
import java.security.cert.X509Certificate
import java.util.Locale
import java.util.concurrent.ConcurrentHashMap
import java.util.concurrent.TimeUnit
import javax.net.ssl.HttpsURLConnection
import javax.net.ssl.SSLContext
import javax.net.ssl.SSLEngine
import javax.net.ssl.SSLPeerUnverifiedException
import javax.net.ssl.SSLSocket
import javax.net.ssl.SSLSocketFactory
import javax.net.ssl.TrustManagerFactory
import javax.net.ssl.X509ExtendedTrustManager
import okhttp3.Call
import okhttp3.Callback
import okhttp3.HttpUrl
import okhttp3.MediaType.Companion.toMediaType
import okhttp3.OkHttpClient
import okhttp3.Request
import okhttp3.RequestBody.Companion.toRequestBody
import okhttp3.Response
import org.conscrypt.Conscrypt

// Brazier daemons on a local network serve a self-signed certificate. Pairing
// invites carry its SHA-256, and only that exact certificate is accepted for
// the pinned host and port. Every other host keeps the system's trust policy.
object BrazierTlsPinning {
  private val pins = ConcurrentHashMap<String, String>()
  private val provider by lazy { Conscrypt.newProvider() }

  // The daemon requires X25519MLKEM768. Even recent Android system providers
  // can omit it from their ClientHello. Use the bundled provider for these
  // clients only, keeping the regular groups for other HTTPS origins.
  private fun socketFactory(trustManager: X509ExtendedTrustManager): SSLSocketFactory {
    val context = SSLContext.getInstance("TLS", provider)
    context.init(null, arrayOf(trustManager), null)
    return context.socketFactory.also {
      Conscrypt.setNamedGroups(it, arrayOf("X25519MLKEM768", "X25519", "P-256", "P-384"))
    }
  }

  fun pin(hostAndPort: String, sha256: String) {
    pins[hostAndPort.lowercase(Locale.ROOT)] = sha256.lowercase(Locale.ROOT)
  }

  fun install(context: Context) {
    OkHttpClientProvider.setOkHttpClientFactory(object : OkHttpClientFactory {
      override fun createNewNetworkModuleClient(): OkHttpClient =
        configure(OkHttpClientProvider.createClientBuilder(context)).build()
    })
  }

  // A background watch keeps the credential and certificate it started with.
  // It must not replace the foreground pin if the user has since paired again.
  fun configure(builder: OkHttpClient.Builder, origin: HttpUrl? = null, pin: String? = null): OkHttpClient.Builder {
    val expected: (String?, Int) -> String? = { host, port ->
      if (origin != null) {
        pin?.takeIf { host.equals(origin.host, ignoreCase = true) && port == origin.port }
      } else {
        host?.let { pins["${it.lowercase(Locale.ROOT)}:$port"] }
      }
    }
    val trustManager = PinningTrustManager(systemTrustManager(), expected)
    return builder.sslSocketFactory(socketFactory(trustManager), trustManager)
      .hostnameVerifier { hostname, session ->
        val hash = expected(hostname, session.peerPort)
        if (hash == null) HttpsURLConnection.getDefaultHostnameVerifier().verify(hostname, session)
        else (session.peerCertificates.firstOrNull() as? X509Certificate)?.let { sha256(it) } == hash
      }
      .addNetworkInterceptor { chain ->
        // Re-pairing can change a pin while OkHttp still has a pooled connection.
        val request = chain.request()
        val hash = expected(request.url.host, request.url.port)
        if (hash != null) {
          val tls = chain.connection()?.socket() as? SSLSocket
          val leaf = tls?.session?.peerCertificates?.firstOrNull() as? X509Certificate
          if (leaf == null || sha256(leaf) != hash) {
            throw SSLPeerUnverifiedException("The host certificate does not match the pinned Brazier certificate.")
          }
        }
        chain.proceed(request)
      }
  }

  private fun systemTrustManager(): X509ExtendedTrustManager {
    val factory = TrustManagerFactory.getInstance(TrustManagerFactory.getDefaultAlgorithm())
    factory.init(null as KeyStore?)
    return factory.trustManagers.filterIsInstance<X509ExtendedTrustManager>().first()
  }

  private fun sha256(certificate: X509Certificate): String =
    MessageDigest.getInstance("SHA-256").digest(certificate.encoded).joinToString("") { "%02x".format(it) }

  private fun verifyPin(chain: Array<X509Certificate>, pin: String) {
    if (chain.isEmpty() || sha256(chain[0]) != pin) {
      throw CertificateException("The host certificate does not match the pinned Brazier certificate.")
    }
  }

  // Conscrypt invokes the host-aware overloads reflectively.
  @Keep
  class PinningTrustManager(
    private val system: X509ExtendedTrustManager,
    private val pinFor: (String?, Int) -> String?,
  ) : X509ExtendedTrustManager() {
    override fun checkServerTrusted(chain: Array<X509Certificate>, authType: String, socket: Socket) {
      val session = (socket as? SSLSocket)?.handshakeSession
      val pin = pinFor(session?.peerHost, session?.peerPort ?: -1)
      if (pin != null) verifyPin(chain, pin) else system.checkServerTrusted(chain, authType, socket)
    }

    override fun checkServerTrusted(chain: Array<X509Certificate>, authType: String, engine: SSLEngine) {
      val pin = pinFor(engine.peerHost, engine.peerPort)
      if (pin != null) verifyPin(chain, pin) else system.checkServerTrusted(chain, authType, engine)
    }

    override fun checkServerTrusted(chain: Array<X509Certificate>, authType: String) =
      system.checkServerTrusted(chain, authType)

    override fun checkClientTrusted(chain: Array<X509Certificate>, authType: String, socket: Socket) =
      system.checkClientTrusted(chain, authType, socket)

    override fun checkClientTrusted(chain: Array<X509Certificate>, authType: String, engine: SSLEngine) =
      system.checkClientTrusted(chain, authType, engine)

    override fun checkClientTrusted(chain: Array<X509Certificate>, authType: String) =
      system.checkClientTrusted(chain, authType)

    override fun getAcceptedIssuers(): Array<X509Certificate> = system.acceptedIssuers
  }
}

class BrazierTlsPinningModule(context: ReactApplicationContext) : ReactContextBaseJavaModule(context) {
  override fun getName() = "BrazierTLSPinning"

  // An invite is untrusted until the person confirms it. Do not change the
  // certificate or reuse the cookies, cache or sockets of an open task.
  @ReactMethod
  fun postPairing(url: String, body: String, sha256: String, promise: Promise) {
    try {
      val request = Request.Builder().url(url)
        .post(body.toRequestBody("application/json".toMediaType())).build()
      require(request.url.isHttps && request.url.encodedPath.matches(Regex("/api/v1/auth/pairings/[^/]+/(preview|claim)")))
      require(sha256.matches(Regex("[0-9a-f]{64}")))
      val client = BrazierTlsPinning.configure(OkHttpClient.Builder(), request.url, sha256)
        .callTimeout(15, TimeUnit.SECONDS).retryOnConnectionFailure(false)
        .followRedirects(false).followSslRedirects(false).build()
      client.newCall(request).enqueue(object : Callback {
        override fun onFailure(call: Call, e: IOException) {
          promise.reject("PAIRING_FAILED", e.toString(), e)
        }

        override fun onResponse(call: Call, response: Response) {
          response.use {
            try {
              val data = it.body
              if (data?.source()?.request(256 * 1024L + 1) == true) {
                throw IOException("The host returned an oversized pairing response.")
              }
              promise.resolve(Arguments.createMap().apply {
                putInt("status", response.code)
                putString("body", data?.string().orEmpty())
              })
            } catch (e: IOException) {
              promise.reject("PAIRING_FAILED", e.toString(), e)
            }
          }
        }
      })
    } catch (e: Exception) {
      promise.reject("PAIRING_FAILED", e.toString(), e)
    }
  }

  @ReactMethod
  fun pin(hostAndPort: String, sha256: String, promise: Promise) {
    BrazierTlsPinning.pin(hostAndPort, sha256)
    promise.resolve(null)
  }
}

class BrazierTlsPinningPackage : ReactPackage {
  override fun createNativeModules(context: ReactApplicationContext): List<NativeModule> =
    listOf(BrazierTlsPinningModule(context))

  override fun createViewManagers(context: ReactApplicationContext): List<ViewManager<*, *>> = emptyList()
}
