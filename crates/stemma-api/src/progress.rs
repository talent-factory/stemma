//! What `clone` and `fetch` report while they run, for a person who waits (STEMMA-502).
//!
//! A clone of a hub can take many seconds: on a local hub with 33 commits and 66 MiB of objects
//! the object stream arrives within a second, and the client needs about twenty more to write
//! the objects durably. The operations tell a [`Progress`] what they are doing; the command line
//! shows it on the standard error of a terminal, and every other caller passes [`Silent`], so
//! the result and its JSON stay the same.
//!
//! The bytes are those of the object stream as the core reads it, after the content encoding is
//! decoded. The core reads the stream as fast as it writes the objects, so the count follows the
//! writing. The protocol sends no size up front, so there is no total to compare it with.

use std::io::{self, BufRead, Read};

use stemma_core::remote::RemoteAddress;
use stemma_core::transport::{Answer, Body, SignIn, SignedIn, Transport, TransportError};

/// What a fetch or a clone reports while it runs. Every method does nothing unless it is
/// implemented.
pub trait Progress {
    /// The fetch from `address` begins; nothing has been sent yet.
    fn fetching(&mut self, _address: &RemoteAddress) {}

    /// The object stream has delivered `bytes` bytes so far. Called after every read, so an
    /// implementation that writes decides itself how often it does.
    fn receiving(&mut self, _bytes: u64) {}

    /// The reading of the object stream is over, with `bytes` bytes in all: `whole` if the
    /// stream was read to its end, and not if it was left before, after a failure of the
    /// carrier, of the stream, or of the store; the error follows.
    fn received(&mut self, _bytes: u64, _whole: bool) {}

    /// The clone checks out the branch `branch`.
    fn checking_out(&mut self, _branch: &str) {}
}

/// The progress that reports nothing.
#[derive(Debug, Clone, Copy, Default)]
pub struct Silent;

impl Progress for Silent {}

/// A transport that passes every request to `inner` and counts the bytes of the answer to a
/// fetch for `progress`. It changes no request and no answer.
pub(crate) struct Observed<'t, 'p> {
    inner: &'t mut dyn Transport,
    progress: &'p mut dyn Progress,
}

impl<'t, 'p> Observed<'t, 'p> {
    pub(crate) fn new(inner: &'t mut dyn Transport, progress: &'p mut dyn Progress) -> Self {
        Self { inner, progress }
    }
}

impl SignIn for Observed<'_, '_> {
    fn challenge(&mut self) -> Result<Answer<'_>, TransportError> {
        self.inner.challenge()
    }

    fn answer_challenge(&mut self, request: &mut dyn Read) -> Result<SignedIn<'_>, TransportError> {
        self.inner.answer_challenge(request)
    }
}

impl Transport for Observed<'_, '_> {
    fn refs(&mut self) -> Result<Answer<'_>, TransportError> {
        self.inner.refs()
    }

    fn fetch(&mut self, request: &mut dyn Read) -> Result<Answer<'_>, TransportError> {
        Ok(match self.inner.fetch(request)? {
            Answer::Message(body) => Answer::Message(Box::new(Counted {
                inner: body,
                bytes: 0,
                ended: false,
                progress: &mut *self.progress,
            })),
            error @ Answer::Error(_) => error,
        })
    }

    fn ref_update(&mut self, request: &mut dyn Read) -> Result<Answer<'_>, TransportError> {
        self.inner.ref_update(request)
    }

    fn submit_statement(&mut self, request: &mut dyn Read) -> Result<Answer<'_>, TransportError> {
        self.inner.submit_statement(request)
    }

    fn statements(&mut self, request: &mut dyn Read) -> Result<Answer<'_>, TransportError> {
        self.inner.statements(request)
    }

    fn record(&mut self, request: &mut dyn Read) -> Result<Answer<'_>, TransportError> {
        self.inner.record(request)
    }

    fn upload(&mut self, request: &mut dyn Read) -> Result<Answer<'_>, TransportError> {
        self.inner.upload(request)
    }

    fn anchor(&mut self, request: &mut dyn Read) -> Result<Answer<'_>, TransportError> {
        self.inner.anchor(request)
    }

    fn anchors(&mut self, request: &mut dyn Read) -> Result<Answer<'_>, TransportError> {
        self.inner.anchors(request)
    }
}

/// The body of the answer to a fetch, which counts what the core reads of it and reports the
/// total when it is dropped, with whether the core met its end. The core reads the end of the
/// stream before it takes the stream as complete, so a body dropped before is one left early.
struct Counted<'b, 'p> {
    inner: Body<'b>,
    bytes: u64,
    ended: bool,
    progress: &'p mut dyn Progress,
}

impl Counted<'_, '_> {
    fn count(&mut self, bytes: usize) {
        if bytes > 0 {
            self.bytes += bytes as u64;
            self.progress.receiving(self.bytes);
        }
    }
}

impl Read for Counted<'_, '_> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let read = self.inner.read(buf)?;
        self.ended |= read == 0 && !buf.is_empty();
        self.count(read);
        Ok(read)
    }
}

impl BufRead for Counted<'_, '_> {
    fn fill_buf(&mut self) -> io::Result<&[u8]> {
        let buffered = self.inner.fill_buf()?;
        self.ended |= buffered.is_empty();
        Ok(buffered)
    }

    fn consume(&mut self, amount: usize) {
        self.inner.consume(amount);
        self.count(amount);
    }
}

impl Drop for Counted<'_, '_> {
    fn drop(&mut self) {
        self.progress.received(self.bytes, self.ended);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// What a progress heard, in order.
    #[derive(Default)]
    struct Heard(Vec<String>);

    impl Progress for Heard {
        fn receiving(&mut self, bytes: u64) {
            self.0.push(format!("receiving {bytes}"));
        }

        fn received(&mut self, bytes: u64, whole: bool) {
            self.0.push(format!("received {bytes} whole={whole}"));
        }
    }

    #[test]
    fn a_counted_body_reports_every_read_and_consume_and_the_total_once() {
        let mut heard = Heard::default();
        {
            let mut body = Counted {
                inner: Box::new(&b"abcdefgh"[..]),
                bytes: 0,
                ended: false,
                progress: &mut heard,
            };
            let mut first = [0; 3];
            body.read_exact(&mut first).unwrap();
            assert_eq!(body.fill_buf().unwrap(), b"defgh");
            body.consume(2);
            let mut rest = Vec::new();
            body.read_to_end(&mut rest).unwrap();
            assert_eq!(rest, b"fgh");
        }
        assert_eq!(
            heard.0,
            [
                "receiving 3",
                "receiving 5",
                "receiving 8",
                "received 8 whole=true"
            ]
        );
    }

    #[test]
    fn a_body_dropped_before_its_end_reports_what_was_read_and_no_whole_stream() {
        let mut heard = Heard::default();
        {
            let mut body = Counted {
                inner: Box::new(&b"abcdefgh"[..]),
                bytes: 0,
                ended: false,
                progress: &mut heard,
            };
            body.consume(0);
            let mut two = [0; 2];
            body.read_exact(&mut two).unwrap();
        }
        assert_eq!(heard.0, ["receiving 2", "received 2 whole=false"]);
    }

    #[test]
    fn a_body_whose_end_is_met_by_fill_buf_is_whole() {
        let mut heard = Heard::default();
        {
            let mut body = Counted {
                inner: Box::new(&b"ab"[..]),
                bytes: 0,
                ended: false,
                progress: &mut heard,
            };
            body.consume(2);
            assert!(body.fill_buf().unwrap().is_empty());
        }
        assert_eq!(heard.0, ["receiving 2", "received 2 whole=true"]);
    }
}
