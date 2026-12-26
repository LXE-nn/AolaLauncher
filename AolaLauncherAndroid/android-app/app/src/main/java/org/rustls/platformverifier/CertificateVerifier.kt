package org.rustls.platformverifier

import android.content.Context
import android.net.http.X509TrustManagerExtensions
import java.io.ByteArrayInputStream
import java.security.KeyStore
import java.security.cert.CertPathValidatorException
import java.security.cert.CertificateException
import java.security.cert.CertificateExpiredException
import java.security.cert.CertificateFactory
import java.security.cert.CertificateNotYetValidException
import java.security.cert.CertificateParsingException
import java.security.cert.X509Certificate
import java.util.Date
import javax.net.ssl.TrustManagerFactory
import javax.net.ssl.X509TrustManager

/**
 * JNI-facing verification result consumed by `rustls-platform-verifier 0.7.1`
 * (`src/verification/android.rs`: fields `code: I` and `message: Ljava/lang/String;`).
 */
class VerificationResult(
    @JvmField val code: Int,
    @JvmField val message: String? = null,
) {
    companion object {
        const val STATUS_OK = 0
        const val STATUS_UNAVAILABLE = 1
        const val STATUS_EXPIRED = 2
        const val STATUS_UNKNOWN_CERT = 3
        const val STATUS_REVOKED = 4
        const val STATUS_INVALID_ENCODING = 5
        const val STATUS_INVALID_EXTENSION = 6
    }
}

/**
 * Android platform TLS certificate chain verifier bridged to `rustls-platform-verifier 0.7.1`.
 * Uses Android's official system `TrustManagerFactory` and `X509TrustManagerExtensions`
 * without weakening certificate validation.
 */
object CertificateVerifier {
    private const val OID_ANY_EKU = "2.5.29.37.0"

    @Volatile
    private var cachedTrustExtensions: X509TrustManagerExtensions? = null

    private fun getTrustExtensions(): X509TrustManagerExtensions? {
        cachedTrustExtensions?.let { return it }
        synchronized(this) {
            cachedTrustExtensions?.let { return it }
            return try {
                val tmf = TrustManagerFactory.getInstance(TrustManagerFactory.getDefaultAlgorithm())
                tmf.init(null as KeyStore?)
                val x509Tm = tmf.trustManagers.firstOrNull { it is X509TrustManager } as? X509TrustManager
                    ?: return null
                X509TrustManagerExtensions(x509Tm).also { cachedTrustExtensions = it }
            } catch (_: Exception) {
                null
            }
        }
    }

    @JvmStatic
    @Suppress("UNUSED_PARAMETER")
    fun verifyCertificateChain(
        context: Context,
        serverName: String,
        authType: String,
        allowedEkus: Array<String>,
        ocspResponse: ByteArray?,
        nowMillis: Long,
        certChain: Array<ByteArray>,
    ): VerificationResult {
        if (certChain.isEmpty()) {
            return VerificationResult(VerificationResult.STATUS_INVALID_ENCODING, "empty certificate chain")
        }

        val certs = try {
            val cf = CertificateFactory.getInstance("X.509")
            Array(certChain.size) { idx ->
                cf.generateCertificate(ByteArrayInputStream(certChain[idx])) as X509Certificate
            }
        } catch (e: Exception) {
            return VerificationResult(
                VerificationResult.STATUS_INVALID_ENCODING,
                e.message ?: "failed to parse X.509 certificate",
            )
        }

        val leaf = certs[0]
        try {
            leaf.checkValidity(Date(nowMillis))
        } catch (e: CertificateExpiredException) {
            return VerificationResult(VerificationResult.STATUS_EXPIRED, e.message ?: "certificate expired")
        } catch (e: CertificateNotYetValidException) {
            return VerificationResult(VerificationResult.STATUS_EXPIRED, e.message ?: "certificate not yet valid")
        }

        try {
            val ekus = leaf.extendedKeyUsage
            if (ekus != null && ekus.isNotEmpty() && allowedEkus.isNotEmpty()) {
                val allowedSet = allowedEkus.toHashSet()
                val ok = ekus.any { it in allowedSet || it == OID_ANY_EKU }
                if (!ok) {
                    return VerificationResult(
                        VerificationResult.STATUS_INVALID_EXTENSION,
                        "certificate EKU does not allow TLS server authentication",
                    )
                }
            }
        } catch (e: CertificateParsingException) {
            return VerificationResult(
                VerificationResult.STATUS_INVALID_EXTENSION,
                e.message ?: "invalid EKU extension",
            )
        }

        val trustExt = getTrustExtensions()
            ?: return VerificationResult(
                VerificationResult.STATUS_UNAVAILABLE,
                "Android system X509TrustManager unavailable",
            )

        return try {
            val effectiveAuthType = authType.ifBlank { "RSA" }
            trustExt.checkServerTrusted(certs, effectiveAuthType, serverName)
            VerificationResult(VerificationResult.STATUS_OK, null)
        } catch (e: CertificateException) {
            classifyCertificateException(e)
        } catch (e: Exception) {
            VerificationResult(
                VerificationResult.STATUS_UNKNOWN_CERT,
                e.message ?: e.javaClass.simpleName,
            )
        }
    }

    private fun classifyCertificateException(root: Throwable): VerificationResult {
        val msg = root.message ?: root.javaClass.simpleName
        var cur: Throwable? = root
        var depth = 0
        while (cur != null && depth < 12) {
            when (cur) {
                is CertificateExpiredException,
                is CertificateNotYetValidException,
                -> return VerificationResult(VerificationResult.STATUS_EXPIRED, cur.message ?: msg)

                is CertPathValidatorException -> {
                    when (cur.reason) {
                        CertPathValidatorException.BasicReason.EXPIRED,
                        CertPathValidatorException.BasicReason.NOT_YET_VALID,
                        -> return VerificationResult(VerificationResult.STATUS_EXPIRED, cur.message ?: msg)

                        CertPathValidatorException.BasicReason.REVOKED,
                        -> return VerificationResult(VerificationResult.STATUS_REVOKED, cur.message ?: msg)

                        else -> {}
                    }
                }
            }
            cur = cur.cause
            depth++
        }
        return VerificationResult(VerificationResult.STATUS_UNKNOWN_CERT, msg)
    }
}
