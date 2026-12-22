package dev.barrelmaker.obscura

import java.net.InetAddress
import java.net.ServerSocket
import java.util.concurrent.CountDownLatch
import java.util.concurrent.LinkedBlockingQueue
import java.util.concurrent.TimeUnit
import java.util.concurrent.atomic.AtomicInteger
import java.util.concurrent.atomic.AtomicReference
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.CompletableDeferred
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.launch
import kotlinx.coroutines.runBlocking
import okhttp3.Response
import okhttp3.WebSocket
import okhttp3.WebSocketListener
import okhttp3.mockwebserver.Dispatcher
import okhttp3.mockwebserver.MockResponse
import okhttp3.mockwebserver.MockWebServer
import okhttp3.mockwebserver.RecordedRequest
import okio.ByteString
import okio.ByteString.Companion.toByteString
import org.junit.Assert.assertArrayEquals
import org.junit.Assert.assertEquals
import org.junit.Assert.assertNotNull
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Assert.fail
import org.junit.Test
import uniffi.obscura_core.HttpRequest
import uniffi.obscura_core.NoHandle
import uniffi.obscura_core.ObscuraException
import uniffi.obscura_core.WebSocketSink

class OkHttpTransportTest {

    private fun withLoopbackServer(block: (MockWebServer) -> Unit) {
        val server = MockWebServer()
        server.start(InetAddress.getByName("127.0.0.1"), 0)
        try {
            block(server)
        } finally {
            server.shutdown()
        }
    }

    private class RecordingSink : WebSocketSink(NoHandle) {
        val opened = CountDownLatch(1)
        val binaryMessages = LinkedBlockingQueue<ByteArray>()
        val textMessages = LinkedBlockingQueue<String>()
        val closedReasons = LinkedBlockingQueue<String>()
        val closedCount = AtomicInteger(0)

        override fun onOpen() {
            opened.countDown()
        }

        override fun onBinary(bytes: ByteArray) {
            binaryMessages.add(bytes)
        }

        override fun onText(text: String) {
            textMessages.add(text)
        }

        override fun onClosed(reason: String) {
            closedCount.incrementAndGet()
            closedReasons.add(reason)
        }
    }

    @Test
    fun tlsOnlyRejectsCleartextWhileHttpBaseUrlAllowsLoopback() = withLoopbackServer { server ->
        server.enqueue(MockResponse().setResponseCode(200).setBody("loopback-ok"))
        val url = "http://127.0.0.1:${server.port}/ping"

        val tlsOnly = OkHttpTransport("https://obscura.example")
        try {
            runBlocking {
                tlsOnly.execute(HttpRequest("GET", url, emptyMap(), null))
            }
            fail("Expected ObscuraException.ConnectionFailed for cleartext downgrade")
        } catch (_: ObscuraException.ConnectionFailed) {
            // expected
        }
        assertEquals(0, server.requestCount)

        val cleartext = OkHttpTransport("http://127.0.0.1:${server.port}")
        val response = runBlocking {
            cleartext.execute(HttpRequest("GET", url, emptyMap(), null))
        }
        assertEquals(200.toUShort(), response.status)
        assertEquals("loopback-ok", response.body.decodeToString())
    }

    @Test
    fun nullBodyPostAndPutSynthesizeEmptyBodyAndForwardHeaders() = withLoopbackServer { server ->
        server.enqueue(MockResponse().setResponseCode(204))
        server.enqueue(MockResponse().setResponseCode(204))

        val baseUrl = "http://127.0.0.1:${server.port}"
        val transport = OkHttpTransport(baseUrl)

        val postHeaders = mapOf(
            "Authorization" to "Bearer post-token",
            "Idempotency-Key" to "idem-post-1",
        )
        val postResp = runBlocking {
            transport.execute(HttpRequest("POST", "$baseUrl/v1/items", postHeaders, null))
        }
        assertEquals(204.toUShort(), postResp.status)

        val recordedPost = server.takeRequest(5, TimeUnit.SECONDS)
        assertNotNull(recordedPost)
        assertEquals("POST", recordedPost!!.method)
        assertEquals("0", recordedPost.getHeader("Content-Length"))
        assertEquals(0L, recordedPost.bodySize)
        assertEquals("Bearer post-token", recordedPost.getHeader("Authorization"))
        assertEquals("idem-post-1", recordedPost.getHeader("Idempotency-Key"))

        val putHeaders = mapOf(
            "Authorization" to "Bearer put-token",
            "Idempotency-Key" to "idem-put-1",
        )
        val putResp = runBlocking {
            transport.execute(HttpRequest("PUT", "$baseUrl/v1/items/1", putHeaders, null))
        }
        assertEquals(204.toUShort(), putResp.status)

        val recordedPut = server.takeRequest(5, TimeUnit.SECONDS)
        assertNotNull(recordedPut)
        assertEquals("PUT", recordedPut!!.method)
        assertEquals("0", recordedPut.getHeader("Content-Length"))
        assertEquals(0L, recordedPut.bodySize)
        assertEquals("Bearer put-token", recordedPut.getHeader("Authorization"))
        assertEquals("idem-put-1", recordedPut.getHeader("Idempotency-Key"))
    }

    @Test
    fun non2xxResponsesAndRetryAfterHeadersPassThroughVerbatim() = withLoopbackServer { server ->
        server.enqueue(MockResponse().setResponseCode(401).setBody("unauthorized"))
        server.enqueue(
            MockResponse()
                .setResponseCode(429)
                .addHeader("Retry-After", "30")
                .setBody("rate-limited"),
        )
        server.enqueue(
            MockResponse()
                .setResponseCode(503)
                .addHeader("Retry-After", "120")
                .setBody("unavailable"),
        )

        val baseUrl = "http://127.0.0.1:${server.port}"
        val transport = OkHttpTransport(baseUrl)

        val resp401 = runBlocking {
            transport.execute(HttpRequest("GET", "$baseUrl/auth", emptyMap(), null))
        }
        assertEquals(401.toUShort(), resp401.status)
        assertEquals("unauthorized", resp401.body.decodeToString())
        assertNull(resp401.retryAfter)

        val resp429 = runBlocking {
            transport.execute(HttpRequest("GET", "$baseUrl/rate", emptyMap(), null))
        }
        assertEquals(429.toUShort(), resp429.status)
        assertEquals("rate-limited", resp429.body.decodeToString())
        assertEquals("30", resp429.retryAfter)

        val resp503 = runBlocking {
            transport.execute(HttpRequest("GET", "$baseUrl/health", emptyMap(), null))
        }
        assertEquals(503.toUShort(), resp503.status)
        assertEquals("unavailable", resp503.body.decodeToString())
        assertEquals("120", resp503.retryAfter)
    }

    @Test
    fun malformedUrlThrowsInvalidArgument() {
        val transport = OkHttpTransport("http://127.0.0.1:1")
        try {
            runBlocking {
                transport.execute(HttpRequest("GET", "not a url", emptyMap(), null))
            }
            fail("Expected ObscuraException.InvalidArgument")
        } catch (_: ObscuraException.InvalidArgument) {
            // expected
        }
    }

    @Test
    fun connectionRefusedThrowsConnectionFailed() {
        val closedPort = ServerSocket(0, 1, InetAddress.getByName("127.0.0.1")).use { it.localPort }
        val baseUrl = "http://127.0.0.1:$closedPort"
        val transport = OkHttpTransport(baseUrl)

        try {
            runBlocking {
                transport.execute(HttpRequest("GET", "$baseUrl/ping", emptyMap(), null))
            }
            fail("Expected ObscuraException.ConnectionFailed")
        } catch (_: ObscuraException.ConnectionFailed) {
            // expected
        }
    }

    @Test
    fun cancellingInFlightRequestAbortsPromptlyWithCancellationException() = withLoopbackServer { server ->
        val requestArrived = CountDownLatch(1)
        val releaseServer = CountDownLatch(1)
        server.dispatcher = object : Dispatcher() {
            override fun dispatch(request: RecordedRequest): MockResponse {
                requestArrived.countDown()
                releaseServer.await(15, TimeUnit.SECONDS)
                return MockResponse().setResponseCode(200).setBody("too-late")
            }
        }

        val baseUrl = "http://127.0.0.1:${server.port}"
        val transport = OkHttpTransport(baseUrl)

        try {
            runBlocking {
                val caught = CompletableDeferred<Throwable>()
                val job = launch(Dispatchers.IO) {
                    try {
                        transport.execute(HttpRequest("GET", "$baseUrl/slow", emptyMap(), null))
                        caught.complete(AssertionError("Expected CancellationException"))
                    } catch (t: Throwable) {
                        caught.complete(t)
                    }
                }

                assertTrue("Server did not receive request", requestArrived.await(5, TimeUnit.SECONDS))
                val cancelStartNanos = System.nanoTime()
                job.cancel()
                job.join()
                val elapsedMs = TimeUnit.NANOSECONDS.toMillis(System.nanoTime() - cancelStartNanos)

                val thrown = caught.await()
                assertTrue(
                    "Expected CancellationException, got ${thrown.javaClass.name}: ${thrown.message}",
                    thrown is CancellationException,
                )
                assertTrue("Cancellation took too long: ${elapsedMs}ms", elapsedMs < 2_000L)
            }
        } finally {
            releaseServer.countDown()
        }
    }

    @Test
    fun websocketDeliversFramesAndCloseSocketIsIdempotentAndSuppressesOnClosed() = withLoopbackServer { server ->
        val serverReceivedBinary = LinkedBlockingQueue<ByteArray>()
        val serverClosed = CountDownLatch(1)

        server.enqueue(
            MockResponse().withWebSocketUpgrade(object : WebSocketListener() {
                override fun onOpen(webSocket: WebSocket, response: Response) {
                    webSocket.send(byteArrayOf(0x01, 0x02, 0x03).toByteString())
                    webSocket.send("hello-gateway")
                }

                override fun onMessage(webSocket: WebSocket, bytes: ByteString) {
                    serverReceivedBinary.add(bytes.toByteArray())
                }

                override fun onClosing(webSocket: WebSocket, code: Int, reason: String) {
                    webSocket.close(1000, null)
                }

                override fun onClosed(webSocket: WebSocket, code: Int, reason: String) {
                    serverClosed.countDown()
                }
            }),
        )

        val baseUrl = "http://127.0.0.1:${server.port}"
        val transport = OkHttpTransport(baseUrl)
        val sink = RecordingSink()

        val handle = transport.openWebsocket("ws://127.0.0.1:${server.port}/ws", sink)
        assertTrue("WebSocket did not open", sink.opened.await(5, TimeUnit.SECONDS))

        val receivedBinary = sink.binaryMessages.poll(5, TimeUnit.SECONDS)
        assertNotNull(receivedBinary)
        assertArrayEquals(byteArrayOf(0x01, 0x02, 0x03), receivedBinary)

        val receivedText = sink.textMessages.poll(5, TimeUnit.SECONDS)
        assertEquals("hello-gateway", receivedText)

        handle.send(byteArrayOf(0x09, 0x08, 0x07))
        val echoedByClient = serverReceivedBinary.poll(5, TimeUnit.SECONDS)
        assertNotNull(echoedByClient)
        assertArrayEquals(byteArrayOf(0x09, 0x08, 0x07), echoedByClient)

        handle.closeSocket()
        handle.closeSocket()

        try {
            handle.send(byteArrayOf(0x00))
            fail("Expected ObscuraException.ConnectionFailed after closeSocket()")
        } catch (_: ObscuraException.ConnectionFailed) {
            // expected
        }

        assertTrue("Server did not observe close", serverClosed.await(5, TimeUnit.SECONDS))
        Thread.sleep(100)
        assertEquals(0, sink.closedCount.get())
    }

    @Test
    fun websocketServerInitiatedCloseFiresOnClosedExactlyOnce() = withLoopbackServer { server ->
        val serverOpened = CountDownLatch(1)
        val serverSocket = AtomicReference<WebSocket>()

        server.enqueue(
            MockResponse().withWebSocketUpgrade(object : WebSocketListener() {
                override fun onOpen(webSocket: WebSocket, response: Response) {
                    serverSocket.set(webSocket)
                    serverOpened.countDown()
                }
            }),
        )

        val baseUrl = "http://127.0.0.1:${server.port}"
        val transport = OkHttpTransport(baseUrl)
        val sink = RecordingSink()

        val handle = transport.openWebsocket("ws://127.0.0.1:${server.port}/ws", sink)
        assertTrue("Client did not observe onOpen", sink.opened.await(5, TimeUnit.SECONDS))
        assertTrue("Server did not observe onOpen", serverOpened.await(5, TimeUnit.SECONDS))

        serverSocket.get().close(1000, "server-shutdown")

        val reason = sink.closedReasons.poll(5, TimeUnit.SECONDS)
        assertNotNull(reason)
        assertTrue("Expected close code in reason: $reason", reason!!.contains("1000"))
        assertTrue("Expected close reason text: $reason", reason.contains("server-shutdown"))

        Thread.sleep(100)
        assertEquals(1, sink.closedCount.get())

        handle.closeSocket()
        assertEquals(1, sink.closedCount.get())
    }
}
