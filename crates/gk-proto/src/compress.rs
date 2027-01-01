//! Per-channel streaming zstd codec shared by `gk-client` and `gatekeeper`.
//!
//! Each [`ZstdStream`] owns an isolated `CCtx` and `DCtx` configured with [`STREAM_LEVEL`], the
//! caller's encoder window ([`SERVER_WINDOW_LOG`] or [`CLIENT_WINDOW_LOG`]) and
//! [`MAX_WINDOW_LOG`] for the decoder, so memory per channel is strictly bounded and compression
//! state is never shared across channels.

use std::{
    io,
    mem::MaybeUninit,
    pin::Pin,
    slice,
    task::{Context, Poll, ready},
};

use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};
use zstd_safe::{
    CCtx, CParameter, DCtx, DParameter, InBuffer, OutBuffer, WriteBuf, zstd_sys::ZSTD_EndDirective,
};

/// Fast compression level with strong ratio on JSON, code and SSE framing.
pub const STREAM_LEVEL: i32 = 1;
/// 32 KiB server encoder sliding window; bounds per-channel encoder memory on the server.
pub const SERVER_WINDOW_LOG: u32 = 15;
/// 128 KiB client encoder sliding window; keeps repeated conversations compressed.
pub const CLIENT_WINDOW_LOG: u32 = 17;
/// 128 KiB maximum decoder window; accepts frames from current and 0.3.5 peers.
pub const MAX_WINDOW_LOG: u32 = 17;

const IN_BUF_SIZE: usize = 16 * 1024;
const OUT_BUF_SIZE: usize = 16 * 1024;

#[derive(Clone, Copy, PartialEq, Eq)]
enum FinishState {
    Open,
    Ending,
    Ended,
}

/// Wraps an async byte stream in one RFC 8878 zstd frame per direction.
///
/// Reads are pull-driven directly into the caller's [`ReadBuf`] with no unbounded lookahead.
/// Decoding stops at the first complete frame: trailing bytes and concatenated frames are ignored
/// without reading further from `inner`, and a skippable frame yields clean EOF. Writes buffer
/// until the output buffer fills or [`AsyncWrite::poll_flush`] / [`AsyncWrite::poll_shutdown`]
/// is called.
pub struct ZstdStream<S> {
    inner: S,
    encoder: CCtx<'static>,
    decoder: DCtx<'static>,
    in_buf: Box<[u8]>,
    in_pos: usize,
    in_len: usize,
    out_buf: Box<[u8]>,
    out_pos: usize,
    out_len: usize,
    started: bool,
    ended: bool,
    decoder_has_output: bool,
    finish: FinishState,
}

impl<S> ZstdStream<S> {
    /// Creates a stream wrapping `inner` with bounded level, encoder `window_log`, and
    /// [`MAX_WINDOW_LOG`] for the decoder.
    pub fn new(inner: S, window_log: u32) -> io::Result<Self> {
        let mut encoder = CCtx::try_create().ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::OutOfMemory,
                "failed to allocate zstd encoder",
            )
        })?;
        encoder
            .set_parameter(CParameter::CompressionLevel(STREAM_LEVEL))
            .map_err(zstd_err)?;
        encoder
            .set_parameter(CParameter::WindowLog(window_log))
            .map_err(zstd_err)?;

        let mut decoder = DCtx::try_create().ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::OutOfMemory,
                "failed to allocate zstd decoder",
            )
        })?;
        // Bounds streaming window allocation; small frames fitting in `in_buf` and the caller's
        // buffer take libzstd's single-pass shortcut without allocating a window.
        decoder
            .set_parameter(DParameter::WindowLogMax(MAX_WINDOW_LOG))
            .map_err(zstd_err)?;

        Ok(Self {
            inner,
            encoder,
            decoder,
            in_buf: vec![0u8; IN_BUF_SIZE].into_boxed_slice(),
            in_pos: 0,
            in_len: 0,
            out_buf: vec![0u8; OUT_BUF_SIZE].into_boxed_slice(),
            out_pos: 0,
            out_len: 0,
            started: false,
            ended: false,
            decoder_has_output: false,
            finish: FinishState::Open,
        })
    }

    fn drain_out(&mut self, cx: &mut Context<'_>) -> Poll<io::Result<()>>
    where
        S: AsyncWrite + Unpin,
    {
        while self.out_pos < self.out_len {
            let written = ready!(
                Pin::new(&mut self.inner).poll_write(cx, &self.out_buf[self.out_pos..self.out_len])
            )?;
            if written == 0 {
                return Poll::Ready(Err(io::Error::from(io::ErrorKind::WriteZero)));
            }
            self.out_pos += written;
        }
        self.out_pos = 0;
        self.out_len = 0;
        Poll::Ready(Ok(()))
    }

    fn poll_end_op(
        &mut self,
        cx: &mut Context<'_>,
        end_op: ZSTD_EndDirective,
    ) -> Poll<io::Result<()>>
    where
        S: AsyncWrite + Unpin,
    {
        loop {
            ready!(self.drain_out(cx))?;
            let mut empty = InBuffer::around(&[]);
            let mut output = OutBuffer::around(&mut self.out_buf[..]);
            let remaining = self
                .encoder
                .compress_stream2(&mut output, &mut empty, end_op)
                .map_err(zstd_err)?;
            self.out_len = output.pos();
            self.out_pos = 0;
            if remaining == 0 && end_op == ZSTD_EndDirective::ZSTD_e_end {
                self.finish = FinishState::Ended;
            }
            if remaining == 0 {
                return self.drain_out(cx);
            }
            if self.out_len == 0 {
                return Poll::Ready(Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "zstd encoder made no progress",
                )));
            }
        }
    }

    fn poll_fill_in(&mut self, cx: &mut Context<'_>) -> Poll<io::Result<bool>>
    where
        S: AsyncRead + Unpin,
    {
        let mut read_buf = ReadBuf::new(&mut self.in_buf);
        ready!(Pin::new(&mut self.inner).poll_read(cx, &mut read_buf))?;
        let n = read_buf.filled().len();
        if n == 0 && !self.started {
            self.ended = true;
            return Poll::Ready(Ok(false));
        }
        if n == 0 {
            return Poll::Ready(Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "truncated zstd stream",
            )));
        }
        self.started = true;
        self.in_pos = 0;
        self.in_len = n;
        Poll::Ready(Ok(true))
    }

    fn decompress_step(&mut self, buf: &mut ReadBuf<'_>) -> io::Result<bool> {
        let mut input = InBuffer::around(&self.in_buf[self.in_pos..self.in_len]);
        let dst_len = buf.remaining();
        #[expect(
            unsafe_code,
            reason = "decompress directly into ReadBuf's uninitialized spare capacity without zeroing it first"
        )]
        // SAFETY: `UninitBuf` and `ZSTD_decompressStream` only write initialized `u8` bytes
        // through `*mut u8` and never de-initialize any already-initialized bytes.
        let unfilled = unsafe { buf.unfilled_mut() };
        let mut uninit = UninitBuf {
            buf: unfilled,
            len: 0,
        };
        let mut output = OutBuffer::around(&mut uninit);
        let hint = self
            .decoder
            .decompress_stream(&mut output, &mut input)
            .map_err(zstd_err)?;
        let consumed = input.pos();
        let produced = output.pos();
        self.in_pos += consumed;
        #[expect(
            unsafe_code,
            reason = "mark the bytes just written by ZSTD_decompressStream as initialized"
        )]
        // SAFETY: `decompress_stream` returned `Ok`, so `zstd-safe` guarantees the first
        // `produced` bytes of `buf`'s unfilled region were initialized (`produced <= dst_len`
        // because `OutBuffer::pos` asserts `pos <= capacity`).
        unsafe {
            buf.assume_init(produced);
        }
        buf.advance(produced);
        if hint == 0 {
            self.ended = true;
            self.decoder_has_output = false;
            return Ok(true);
        }
        if produced > 0 {
            // A full caller buffer may leave decompressed bytes inside DCtx that must be drained
            // before polling `inner` again, or keep-alive reads would deadlock.
            self.decoder_has_output = produced == dst_len;
            return Ok(true);
        }
        if self.in_pos == self.in_len {
            self.decoder_has_output = false;
            return Ok(false);
        }
        if consumed == 0 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "zstd decoder made no progress",
            ));
        }
        Ok(false)
    }
}

impl<S: AsyncRead + AsyncWrite + Unpin> AsyncRead for ZstdStream<S> {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        let this = &mut *self;
        if this.ended || buf.remaining() == 0 {
            return Poll::Ready(Ok(()));
        }

        loop {
            let needs_input = this.in_pos == this.in_len && !this.decoder_has_output;
            if needs_input && !ready!(this.poll_fill_in(cx))? {
                return Poll::Ready(Ok(()));
            }
            if this.decompress_step(buf)? {
                return Poll::Ready(Ok(()));
            }
        }
    }
}

impl<S: AsyncRead + AsyncWrite + Unpin> AsyncWrite for ZstdStream<S> {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        let this = &mut *self;
        if this.finish != FinishState::Open {
            return Poll::Ready(Err(io::Error::from(io::ErrorKind::BrokenPipe)));
        }
        // `russh::ChannelTx::poll_write` rejects empty slices with `WriteZero`.
        if buf.is_empty() {
            return Poll::Ready(Ok(0));
        }

        let mut input = InBuffer::around(buf);
        loop {
            ready!(this.drain_out(cx))?;
            let mut output = OutBuffer::around(&mut this.out_buf[..]);
            this.encoder
                .compress_stream2(&mut output, &mut input, ZSTD_EndDirective::ZSTD_e_continue)
                .map_err(zstd_err)?;
            this.out_len = output.pos();
            this.out_pos = 0;
            if input.pos() > 0 {
                return Poll::Ready(Ok(input.pos()));
            }
            if this.out_len == 0 {
                return Poll::Ready(Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "zstd encoder made no progress",
                )));
            }
        }
    }

    // Switching from an interrupted `ZSTD_e_flush` back to `ZSTD_e_continue` in `poll_write`
    // relies on single-threaded `nbWorkers == 0` (`zstd-safe` default).
    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        let this = &mut *self;
        if this.finish == FinishState::Open {
            ready!(this.poll_end_op(cx, ZSTD_EndDirective::ZSTD_e_flush))?;
        } else {
            ready!(this.drain_out(cx))?;
        }
        Pin::new(&mut this.inner).poll_flush(cx)
    }

    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        let this = &mut *self;
        if this.finish == FinishState::Ended {
            ready!(this.drain_out(cx))?;
        } else {
            this.finish = FinishState::Ending;
            ready!(this.poll_end_op(cx, ZSTD_EndDirective::ZSTD_e_end))?;
        }
        Pin::new(&mut this.inner).poll_shutdown(cx)
    }
}

struct UninitBuf<'a> {
    buf: &'a mut [MaybeUninit<u8>],
    len: usize,
}

#[expect(
    unsafe_code,
    reason = "zstd_safe::WriteBuf has no safe MaybeUninit impl; wrapping ReadBuf::unfilled_mut avoids zeroing spare capacity on every poll_read"
)]
// SAFETY:
// - `as_mut_ptr` points to `self.buf`, valid for writing `capacity()` (`self.buf.len()`) bytes;
//   neither changes while mutably borrowed.
// - `as_slice` covers only `self.buf[..self.len]`, starting empty and extended only by
//   `filled_until(n)`, whose caller guarantees those `n` bytes are initialized.
unsafe impl WriteBuf for UninitBuf<'_> {
    fn as_slice(&self) -> &[u8] {
        // SAFETY: `self.len` starts at 0 and only updates in `filled_until` when
        // `n <= self.buf.len()`; `filled_until`'s caller guarantees those `n` bytes are initialized.
        unsafe { slice::from_raw_parts(self.buf.as_ptr().cast::<u8>(), self.len) }
    }

    fn capacity(&self) -> usize {
        self.buf.len()
    }

    fn as_mut_ptr(&mut self) -> *mut u8 {
        self.buf.as_mut_ptr().cast::<u8>()
    }

    unsafe fn filled_until(&mut self, n: usize) {
        if n <= self.buf.len() {
            self.len = n;
        }
    }
}

fn zstd_err(code: usize) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, zstd_safe::get_error_name(code))
}

#[cfg(test)]
mod tests {
    use std::{mem::size_of, task::Waker};

    use tokio::io::{AsyncReadExt, AsyncWriteExt, DuplexStream, duplex};

    use super::*;

    const _: () = {
        const fn assert_send_unpin<T: Send + Unpin>() {}
        assert_send_unpin::<ZstdStream<DuplexStream>>();
        assert!(size_of::<ZstdStream<DuplexStream>>() < 512);
    };

    struct RecordStream {
        buf: Vec<u8>,
        pos: usize,
        read_max_chunk: usize,
        read_pending_every: bool,
        read_should_pending: bool,
        write_max_chunk: usize,
        write_zero: bool,
        saw_empty_write: bool,
        pending_once: bool,
        shutdowns: usize,
    }

    impl RecordStream {
        fn from_bytes(bytes: Vec<u8>) -> Self {
            Self {
                buf: bytes,
                pos: 0,
                read_max_chunk: usize::MAX,
                read_pending_every: false,
                read_should_pending: false,
                write_max_chunk: 7,
                write_zero: false,
                saw_empty_write: false,
                pending_once: false,
                shutdowns: 0,
            }
        }
    }

    impl AsyncRead for RecordStream {
        fn poll_read(
            mut self: Pin<&mut Self>,
            cx: &mut Context<'_>,
            buf: &mut ReadBuf<'_>,
        ) -> Poll<io::Result<()>> {
            if self.read_pending_every && self.read_should_pending {
                self.read_should_pending = false;
                cx.waker().wake_by_ref();
                return Poll::Pending;
            }
            let n = buf
                .remaining()
                .min(self.buf.len() - self.pos)
                .min(self.read_max_chunk);
            buf.put_slice(&self.buf[self.pos..self.pos + n]);
            self.pos += n;
            if self.read_pending_every && n > 0 {
                self.read_should_pending = true;
            }
            Poll::Ready(Ok(()))
        }
    }

    impl AsyncWrite for RecordStream {
        fn poll_write(
            mut self: Pin<&mut Self>,
            cx: &mut Context<'_>,
            buf: &[u8],
        ) -> Poll<io::Result<usize>> {
            if buf.is_empty() {
                self.saw_empty_write = true;
                return Poll::Ready(Err(io::Error::from(io::ErrorKind::WriteZero)));
            }
            if self.pending_once {
                self.pending_once = false;
                cx.waker().wake_by_ref();
                return Poll::Pending;
            }
            if self.write_zero {
                return Poll::Ready(Ok(0));
            }
            let n = buf.len().min(self.write_max_chunk);
            self.buf.extend_from_slice(&buf[..n]);
            Poll::Ready(Ok(n))
        }

        fn poll_flush(self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<io::Result<()>> {
            Poll::Ready(Ok(()))
        }

        fn poll_shutdown(mut self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<io::Result<()>> {
            self.shutdowns += 1;
            Poll::Ready(Ok(()))
        }
    }

    fn encode_with_window(data: &[u8], window_log: u32) -> Vec<u8> {
        let mut cctx = CCtx::try_create().expect("encoder");
        cctx.set_parameter(CParameter::WindowLog(window_log))
            .expect("window log");
        cctx.set_parameter(CParameter::ChecksumFlag(true))
            .expect("checksum flag");
        let mut out = Vec::with_capacity(data.len() + 64);
        let mut input = InBuffer::around(data);
        loop {
            let pos = out.len();
            let mut output = OutBuffer::around_pos(&mut out, pos);
            let remaining = cctx
                .compress_stream2(&mut output, &mut input, ZSTD_EndDirective::ZSTD_e_end)
                .expect("compress");
            if remaining == 0 && input.pos() == data.len() {
                break;
            }
        }
        out
    }

    fn decode_single_frame(wire: &[u8]) -> Vec<u8> {
        let mut dctx = DCtx::try_create().expect("decoder");
        let mut input = InBuffer::around(wire);
        let mut out = Vec::new();
        let mut chunk = vec![0u8; 16 * 1024];
        loop {
            let mut output = OutBuffer::around(&mut chunk[..]);
            let hint = dctx
                .decompress_stream(&mut output, &mut input)
                .expect("decode single frame");
            let n = output.pos();
            out.extend_from_slice(&chunk[..n]);
            if hint == 0 {
                assert_eq!(input.pos(), wire.len(), "trailing bytes after first frame");
                return out;
            }
            assert!(
                n > 0 || input.pos() < wire.len(),
                "incomplete frame before EOF"
            );
        }
    }

    fn pseudo_random(len: usize) -> Vec<u8> {
        let mut state: u64 = 0x9E37_79B9_7F4A_7C15;
        (0..len)
            .map(|_| {
                state ^= state << 13;
                state ^= state >> 7;
                state ^= state << 17;
                (state & 0xFF) as u8
            })
            .collect()
    }

    #[tokio::test]
    async fn roundtrips_across_sizes_and_compresses_repetitive_payloads() {
        let cases: Vec<(&str, Vec<u8>, bool)> = vec![
            ("empty", Vec::new(), false),
            ("one byte", vec![b'x'], false),
            (
                "15 KiB repetitive",
                b"hello gatekeeper!\n".repeat(853),
                true,
            ),
            (
                "16 KiB repetitive",
                b"{\"role\":\"user\"}\n".repeat(1024),
                true,
            ),
            (
                "1 MiB repetitive",
                b"delta streaming payload\n".repeat(43_691),
                true,
            ),
            ("256 KiB random", pseudo_random(256 * 1024), false),
        ];

        for (name, payload, should_compress) in cases {
            let wire = RecordStream::from_bytes(Vec::new());
            let mut writer = ZstdStream::new(wire, SERVER_WINDOW_LOG).expect("writer");
            writer.write_all(&payload).await.expect(name);
            let encoder_size = writer.encoder.sizeof();
            assert!(
                payload.len() <= 128 * 1024 || (128 * 1024..400_000).contains(&encoder_size),
                "{name}: expected initialized level-1 windowLog-15 CCtx size in 128 KiB..400 KB, got {encoder_size}"
            );
            writer.shutdown().await.expect(name);
            let compressed = writer.inner.buf;
            assert!(
                !should_compress || compressed.len() * 4 < payload.len(),
                "{name}: expected >4x compression, got {} -> {}",
                payload.len(),
                compressed.len()
            );

            let mut reader =
                ZstdStream::new(RecordStream::from_bytes(compressed), CLIENT_WINDOW_LOG)
                    .expect("reader");
            let mut got = Vec::new();
            reader.read_to_end(&mut got).await.expect(name);
            assert_eq!(got, payload, "{name}: roundtrip mismatch");
            let decoder_size = reader.decoder.sizeof();
            assert!(
                decoder_size < 300_000,
                "{name}: expected windowLog-15 DCtx size below 300 KB, got {decoder_size}"
            );
        }

        // Client window (17) uses the larger encoder window and decodes on a server reader.
        let payload = pseudo_random(200 * 1024);
        let mut client_writer =
            ZstdStream::new(RecordStream::from_bytes(Vec::new()), CLIENT_WINDOW_LOG)
                .expect("client writer");
        client_writer
            .write_all(&payload)
            .await
            .expect("client write");
        let client_encoder_size = client_writer.encoder.sizeof();
        assert!(
            (400_000..1_100_000).contains(&client_encoder_size),
            "expected initialized level-1 windowLog-17 CCtx size in 400 KB..1.1 MB, got {client_encoder_size}"
        );
        client_writer.shutdown().await.expect("client shutdown");
        let mut server_reader = ZstdStream::new(
            RecordStream::from_bytes(client_writer.inner.buf),
            SERVER_WINDOW_LOG,
        )
        .expect("server reader");
        let mut decoded = Vec::new();
        server_reader
            .read_to_end(&mut decoded)
            .await
            .expect("server decode");
        assert_eq!(decoded, payload);
    }

    #[tokio::test]
    async fn bidirectional_keep_alive_and_tiny_reads_do_not_deadlock() {
        let (client_io, server_io) = duplex(1024 * 1024);
        let mut client = ZstdStream::new(client_io, CLIENT_WINDOW_LOG).expect("client");
        let mut server = ZstdStream::new(server_io, SERVER_WINDOW_LOG).expect("server");

        let req1 = b"POST /v1/messages HTTP/1.1\r\nContent-Length: 5\r\n\r\nturn1";
        let resp1 = b"HTTP/1.1 200 OK\r\nContent-Length: 4\r\n\r\nok-1";
        let req2 = b"GET /second HTTP/1.1\r\n\r\n";
        let resp2 = b"ok-2:".repeat(13_107); // >64 KiB, drained in 256-byte reads without EOF

        client.write_all(req1).await.expect("write req1");
        client.flush().await.expect("flush req1");
        let mut got1 = vec![0u8; req1.len()];
        server.read_exact(&mut got1).await.expect("read req1");
        assert_eq!(got1, req1);
        server.write_all(resp1).await.expect("write resp1");
        server.flush().await.expect("flush resp1");
        let mut r1 = vec![0u8; resp1.len()];
        client.read_exact(&mut r1).await.expect("read resp1");
        assert_eq!(r1, resp1);

        client.write_all(req2).await.expect("write req2");
        client.flush().await.expect("flush req2");
        let mut got2 = vec![0u8; req2.len()];
        server.read_exact(&mut got2).await.expect("read req2");
        assert_eq!(got2, req2);
        server.write_all(&resp2).await.expect("write resp2");
        server.flush().await.expect("flush resp2");

        let mut r2 = Vec::with_capacity(resp2.len());
        let mut chunk = [0u8; 256];
        while r2.len() < resp2.len() {
            let n = client.read(&mut chunk).await.expect("read resp2 chunk");
            assert!(n > 0, "unexpected EOF reading resp2");
            r2.extend_from_slice(&chunk[..n]);
        }
        assert_eq!(r2, resp2);

        client.shutdown().await.expect("client shutdown");
        let mut tail = Vec::new();
        server
            .read_to_end(&mut tail)
            .await
            .expect("read client eof");
        assert_eq!(tail, b"");
        server.shutdown().await.expect("server shutdown");
        let mut server_tail = Vec::new();
        client
            .read_to_end(&mut server_tail)
            .await
            .expect("read server eof");
        assert_eq!(server_tail, b"");
    }

    #[tokio::test]
    async fn sse_chunks_arrive_incrementally_before_shutdown() {
        let (tx, rx) = duplex(16 * 1024);
        let mut writer = ZstdStream::new(tx, SERVER_WINDOW_LOG).expect("writer");
        let mut reader = ZstdStream::new(rx, CLIENT_WINDOW_LOG).expect("reader");

        for i in 0..50 {
            let chunk = format!("data: {i}\n\n");
            writer
                .write_all(chunk.as_bytes())
                .await
                .expect("write chunk");
            writer.flush().await.expect("flush chunk");

            let mut got = vec![0u8; chunk.len()];
            reader.read_exact(&mut got).await.expect("read chunk");
            assert_eq!(got, chunk.as_bytes(), "chunk {i}");
        }

        writer.shutdown().await.expect("shutdown");
        let mut end = Vec::new();
        reader.read_to_end(&mut end).await.expect("eof");
        assert_eq!(end, b"");
    }

    #[tokio::test]
    async fn rejects_oversized_window_corrupt_and_truncated_streams_and_accepts_empty() {
        let valid = encode_with_window(&b"payload".repeat(200), SERVER_WINDOW_LOG);
        let peer_035_payload = vec![b'b'; 200 * 1024];
        let peer_035 = encode_with_window(&peer_035_payload, MAX_WINDOW_LOG);
        let too_large = encode_with_window(&vec![b'a'; 300 * 1024], MAX_WINDOW_LOG + 1);
        let mut corrupt = valid.clone();
        let mid = corrupt.len() / 2;
        corrupt[mid] ^= 0xFF;
        let truncated = valid[..valid.len() - 1].to_vec();

        let mut check =
            ZstdStream::new(RecordStream::from_bytes(valid), SERVER_WINDOW_LOG).expect("reader");
        let mut decoded = Vec::new();
        check.read_to_end(&mut decoded).await.expect("valid frame");
        assert_eq!(decoded, b"payload".repeat(200));

        let mut compat =
            ZstdStream::new(RecordStream::from_bytes(peer_035), SERVER_WINDOW_LOG).expect("compat");
        let mut compat_out = Vec::new();
        compat
            .read_to_end(&mut compat_out)
            .await
            .expect("windowLog 17 frame from 0.3.5 peer");
        assert_eq!(compat_out, peer_035_payload);

        let mut empty = ZstdStream::new(RecordStream::from_bytes(Vec::new()), SERVER_WINDOW_LOG)
            .expect("empty");
        let mut out = Vec::new();
        empty.read_to_end(&mut out).await.expect("empty clean EOF");
        assert_eq!(out, b"");

        let cases = [
            ("windowLog 18", too_large, "memory"),
            ("corrupt frame", corrupt, "checksum"),
            ("truncated by 1 byte", truncated, "truncated"),
            ("single stray byte", vec![0x28], "truncated"),
        ];

        for (name, wire, needle) in cases {
            let mut reader =
                ZstdStream::new(RecordStream::from_bytes(wire), SERVER_WINDOW_LOG).expect("reader");
            let mut buf = Vec::new();
            let err = reader.read_to_end(&mut buf).await.expect_err(name);
            assert_eq!(err.kind(), io::ErrorKind::InvalidData, "{name}: {err}");
            assert!(
                err.to_string().contains(needle),
                "{name}: expected error containing {needle:?}, got {err}"
            );
        }
    }

    #[tokio::test]
    async fn empty_write_is_ignored_and_shutdown_is_idempotent_across_pending() {
        let mut stream = ZstdStream::new(RecordStream::from_bytes(Vec::new()), SERVER_WINDOW_LOG)
            .expect("stream");
        let wrote = stream.write(&[]).await.expect("empty write");
        assert_eq!(wrote, 0);
        assert!(!stream.inner.saw_empty_write);

        stream.write_all(b"hello world").await.expect("write");
        stream.inner.pending_once = true;
        stream.flush().await.expect("flush across pending");
        stream.inner.pending_once = true;
        stream
            .shutdown()
            .await
            .expect("first shutdown across pending");
        let wire_len = stream.inner.buf.len();
        stream.shutdown().await.expect("second shutdown");
        assert_eq!(stream.inner.buf.len(), wire_len);
        assert_eq!(stream.inner.shutdowns, 2);
        assert!(!stream.inner.saw_empty_write);

        let err = stream
            .write(b"after")
            .await
            .expect_err("write after shutdown");
        assert_eq!(err.kind(), io::ErrorKind::BrokenPipe);

        assert_eq!(decode_single_frame(&stream.inner.buf), b"hello world");
    }

    #[tokio::test]
    async fn async_edge_paths_mid_frame_pending_write_zero_and_ending_state() {
        let mut cx = Context::from_waker(Waker::noop());

        // Mid-frame Pending with 1-byte reads.
        let payload = b"hello gatekeeper streaming".repeat(20);
        let mut r_io = RecordStream::from_bytes(encode_with_window(&payload, SERVER_WINDOW_LOG));
        r_io.read_max_chunk = 1;
        r_io.read_pending_every = true;
        r_io.read_should_pending = true;
        let mut reader = ZstdStream::new(r_io, SERVER_WINDOW_LOG).expect("reader");
        let mut got = Vec::new();
        reader.read_to_end(&mut got).await.expect("fragmented read");
        assert_eq!(got, payload);

        // WriteZero in drain_out during large incompressible write.
        let rand_data = pseudo_random(256 * 1024);
        let mut wz_io = RecordStream::from_bytes(Vec::new());
        wz_io.write_zero = true;
        let mut wz = ZstdStream::new(wz_io, SERVER_WINDOW_LOG).expect("wz");
        let err = wz.write_all(&rand_data).await.expect_err("write zero");
        assert_eq!(err.kind(), io::ErrorKind::WriteZero);

        // Pending inside poll_write's drain_out, followed by flush and shutdown.
        let mut wp_io = RecordStream::from_bytes(Vec::new());
        wp_io.write_max_chunk = 100;
        wp_io.pending_once = true;
        let mut wp = ZstdStream::new(wp_io, SERVER_WINDOW_LOG).expect("wp");
        wp.write_all(&rand_data).await.expect("write with pending");
        wp.flush().await.expect("flush after pending write");
        wp.shutdown().await.expect("shutdown after pending write");
        assert_eq!(decode_single_frame(&wp.inner.buf), rand_data);

        // Repeated flush before any write, then shutdown emits one valid empty frame.
        let mut empty = ZstdStream::new(RecordStream::from_bytes(Vec::new()), SERVER_WINDOW_LOG)
            .expect("empty");
        empty.flush().await.expect("flush before write");
        empty.flush().await.expect("second flush before write");
        assert_eq!(empty.inner.buf, b"");
        empty.shutdown().await.expect("empty shutdown");
        assert_eq!(decode_single_frame(&empty.inner.buf), b"");

        // FinishState::Ending across Pending rejects writes and preserves flush draining.
        let mut end_io = RecordStream::from_bytes(Vec::new());
        end_io.write_max_chunk = 8 * 1024;
        let mut ending = ZstdStream::new(end_io, SERVER_WINDOW_LOG).expect("ending");
        ending.write_all(&rand_data[..200 * 1024]).await.expect("w");
        ending.inner.pending_once = true;
        assert!(Pin::new(&mut ending).poll_shutdown(&mut cx).is_pending());
        assert!(ending.finish == FinishState::Ending);
        let err = ending.write(b"mid-end").await.expect_err("write mid-end");
        assert_eq!(err.kind(), io::ErrorKind::BrokenPipe);
        ending.flush().await.expect("flush while ending");
        ending.shutdown().await.expect("finish shutdown");
        assert_eq!(
            decode_single_frame(&ending.inner.buf),
            &rand_data[..200 * 1024]
        );
    }

    #[expect(
        unsafe_code,
        reason = "read untouched sentinel bytes from a backing array initialized before ReadBuf::uninit"
    )]
    fn assert_tail_sentinel(backing: &[MaybeUninit<u8>], start: usize, sentinel: u8, name: &str) {
        assert!(
            backing[start..]
                .iter()
                // SAFETY: callers initialize every slot of `backing` to `sentinel` before
                // wrapping it in `ReadBuf::uninit`, and `ZstdStream` only writes initialized `u8`s.
                .all(|b| unsafe { b.assume_init() } == sentinel),
            "{name}: bytes beyond {start} were modified"
        );
    }

    #[test]
    fn decompresses_into_uninit_read_buf_without_zeroing_tail() {
        const SENTINEL: u8 = 0xA5;
        let mut cx = Context::from_waker(Waker::noop());
        let small = b"hello uninit";
        let small_wire = encode_with_window(small, SERVER_WINDOW_LOG);

        // Partial fill: empty, prefixed, and with pre-initialized spare bytes below and above end.
        for (name, prefix, spare_init) in [
            ("empty", b"".as_slice(), 0),
            ("prefixed", b"pre:".as_slice(), 0),
            ("spare below end", b"pre:".as_slice(), 4),
            ("spare above end", b"pre:".as_slice(), 20),
        ] {
            let mut reader = ZstdStream::new(
                RecordStream::from_bytes(small_wire.clone()),
                SERVER_WINDOW_LOG,
            )
            .expect(name);
            let mut backing = [MaybeUninit::new(SENTINEL); 128];
            let mut buf = ReadBuf::uninit(&mut backing);
            buf.put_slice(prefix);
            if spare_init > 0 {
                buf.put_slice(&vec![0x5Au8; spare_init]);
                buf.set_filled(prefix.len());
            }
            let poll = Pin::new(&mut reader).poll_read(&mut cx, &mut buf);
            assert!(
                matches!(poll, Poll::Ready(Ok(()))),
                "{name}: unexpected poll: {poll:?}"
            );
            let expected: Vec<u8> = [prefix, small.as_slice()].concat();
            let expected_init = expected.len().max(prefix.len() + spare_init);
            assert_eq!(buf.filled(), expected.as_slice(), "{name}");
            assert_eq!(buf.initialized().len(), expected_init, "{name}");
            assert_tail_sentinel(&backing, expected_init, SENTINEL, name);
        }

        // Multi-chunk: full fills set `decoder_has_output`, final partial fill keeps tail.
        let large = b"uninit-chunk-0123\n".repeat(400);
        let mut large_reader = ZstdStream::new(
            RecordStream::from_bytes(encode_with_window(&large, SERVER_WINDOW_LOG)),
            SERVER_WINDOW_LOG,
        )
        .expect("large reader");
        let mut collected = Vec::with_capacity(large.len());
        let mut saw_decoder_has_output = false;
        let mut saw_partial_tail = false;
        loop {
            let mut chunk_backing = [MaybeUninit::new(SENTINEL); 1024];
            let mut chunk_buf = ReadBuf::uninit(&mut chunk_backing);
            let poll = Pin::new(&mut large_reader).poll_read(&mut cx, &mut chunk_buf);
            assert!(
                matches!(poll, Poll::Ready(Ok(()))),
                "unexpected poll: {poll:?}"
            );
            let n = chunk_buf.filled().len();
            if n == 0 {
                break;
            }
            assert_eq!(chunk_buf.initialized().len(), n);
            saw_decoder_has_output |= large_reader.decoder_has_output;
            collected.extend_from_slice(chunk_buf.filled());
            if n < chunk_backing.len() {
                saw_partial_tail = true;
                assert_tail_sentinel(&chunk_backing, n, SENTINEL, "partial chunk");
            }
        }
        assert!(
            saw_decoder_has_output,
            "expected full fill to buffer output"
        );
        assert!(saw_partial_tail, "expected final partial chunk");
        assert_eq!(collected, large);

        // Error path leaves `buf.filled()` and `buf.initialized()` empty, including when the
        // checksum fails after decoding the payload into the caller's spare capacity.
        let mut bad_checksum = small_wire;
        *bad_checksum.last_mut().expect("non-empty frame") ^= 0xFF;
        for (name, wire) in [
            ("invalid magic", b"not-zstd".to_vec()),
            ("bad checksum", bad_checksum),
        ] {
            let mut err_reader =
                ZstdStream::new(RecordStream::from_bytes(wire), SERVER_WINDOW_LOG).expect(name);
            let mut err_backing = [MaybeUninit::new(SENTINEL); 128];
            let mut err_buf = ReadBuf::uninit(&mut err_backing);
            let poll = Pin::new(&mut err_reader).poll_read(&mut cx, &mut err_buf);
            let Poll::Ready(Err(err)) = poll else {
                panic!("{name}: expected Ready(Err), got {poll:?}");
            };
            assert_eq!(err.kind(), io::ErrorKind::InvalidData, "{name}: {err}");
            assert!(
                err_buf.filled().is_empty(),
                "{name}: filled must stay empty"
            );
            assert!(
                err_buf.initialized().is_empty(),
                "{name}: initialized must stay empty"
            );
        }
    }
}
