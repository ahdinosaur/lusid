use std::io::{BufRead, Read};
use std::pin::Pin;
use std::task::{Context, Poll, ready};

use bytes::Bytes;
use tokio::io::{AsyncBufRead, AsyncRead, ReadBuf};
use tokio::sync::mpsc;

/// Read byte data from an SSH channel stream.
///
/// Implements AsyncRead, AsyncBufRead, Read, and BufRead.
pub struct ReadStream {
    recv: mpsc::UnboundedReceiver<Bytes>,
    buffer: Option<(Bytes, usize)>,
}

impl ReadStream {
    pub(crate) fn from_recv(recv: mpsc::UnboundedReceiver<Bytes>) -> Self {
        Self { recv, buffer: None }
    }

    fn consume_internal(&mut self, amt: usize) {
        if let Some((buf, offset)) = &mut self.buffer {
            *offset += amt;
            debug_assert!(*offset <= buf.len());
            if *offset == buf.len() {
                self.buffer = None;
            }
        } else {
            debug_assert!(amt == 0);
        }
    }
}

impl AsyncRead for ReadStream {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<std::io::Result<()>> {
        let read_buf = ready!(self.as_mut().poll_fill_buf(cx))?;
        // What the caller's buffer still takes, which is less than its
        // capacity once it holds bytes of an earlier read.
        let amt = std::cmp::min(read_buf.len(), buf.remaining());
        buf.put_slice(&read_buf[..amt]);
        self.consume(amt);
        Poll::Ready(Ok(()))
    }
}

impl AsyncBufRead for ReadStream {
    fn poll_fill_buf(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<std::io::Result<&[u8]>> {
        let this = self.get_mut();

        if this.buffer.is_none() {
            let opt_data = ready!(this.recv.poll_recv(cx));
            this.buffer = opt_data.map(|data| (data, 0));
        }

        Poll::Ready(Ok(this
            .buffer
            .as_ref()
            .map(|(buf, offset)| &buf[*offset..])
            .unwrap_or(&[])))
    }

    fn consume(self: Pin<&mut Self>, amt: usize) {
        let this = self.get_mut();
        this.consume_internal(amt)
    }
}

impl Read for ReadStream {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        let read_buf = self.fill_buf()?;
        let amt = std::cmp::min(read_buf.len(), buf.len());
        buf[..amt].copy_from_slice(&read_buf[..amt]);
        self.consume(amt);
        Ok(amt)
    }
}

impl BufRead for ReadStream {
    fn fill_buf(&mut self) -> std::io::Result<&[u8]> {
        if self.buffer.is_none() {
            let opt_data = self.recv.blocking_recv();
            self.buffer = opt_data.map(|data| (data, 0));
        }

        Ok(self
            .buffer
            .as_ref()
            .map(|(buf, offset)| &buf[*offset..])
            .unwrap_or(&[]))
    }

    fn consume(&mut self, amt: usize) {
        self.consume_internal(amt)
    }
}

#[cfg(test)]
mod tests {
    use tokio::io::AsyncReadExt;

    use super::*;

    /// A reader that fills one buffer over several reads, as `read_to_end`
    /// does, hands in a buffer that already holds bytes: a chunk is cut to
    /// what the buffer still takes, and the rest comes with the next read.
    #[tokio::test]
    async fn a_chunk_larger_than_what_the_buffer_still_takes_is_read_whole_over_two_reads() {
        let (send, recv) = mpsc::unbounded_channel();
        let chunks = [vec![b'a'; 40], vec![b'b'; 64], vec![b'c'; 300]];
        for chunk in &chunks {
            send.send(Bytes::from(chunk.clone())).unwrap();
        }
        drop(send);
        let mut stream = ReadStream::from_recv(recv);

        let mut read = Vec::new();
        AsyncReadExt::read_to_end(&mut stream, &mut read)
            .await
            .unwrap();

        assert_eq!(read, chunks.concat());
    }
}
