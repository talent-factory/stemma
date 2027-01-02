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
use std::time::{Duration, Instant};

use stemma_core::remote::RemoteAddress;
use stemma_core::repository::{CloneError, FetchError};
use stemma_core::transport::{Answer, Body, SignIn, SignedIn, Transport, TransportError};

/// What a fetch or a clone reports while it runs. Every method does nothing unless it is
/// implemented.
pub trait Progress {
    /// The fetch from `address` begins; nothing has been sent yet.
    fn fetching(&mut self, _address: &RemoteAddress) {}

    /// The object stream has delivered `bytes` bytes so far. Called after every read, so an
    /// implementation that writes decides itself how often it does.
    fn receiving(&mut self, _bytes: u64) {}

    /// The object stream is over, with `bytes` bytes in all, read in `took` from the answer of
    /// the hub to the end of the reading. Called once the fetch has returned: `whole` if the
    /// core read the stream to its end and took it as complete, and not if the stream failed,
    /// by a failure of the carrier, a stream cut off or malformed, or a failure of the store; the
    /// error follows. A step after the stream that fails does not make it less whole.
    fn received(&mut self, _bytes: u64, _took: Duration, _whole: bool) {}

    /// The clone checks out the branch `branch`.
    fn checking_out(&mut self, _branch: &str) {}
}

/// The progress that reports nothing.
#[derive(Debug, Clone, Copy, Default)]
pub struct Silent;

impl Progress for Silent {}

/// A transport that passes every request to `inner` and counts the bytes of the answer to a
/// fetch for `progress`. It changes no request and no answer. Its end is told by
/// [`Observed::finish_fetch`] or [`Observed::finish_clone`], with the result of the core.
pub(crate) struct Observed<'t, 'p> {
    inner: &'t mut dyn Transport,
    progress: &'p mut dyn Progress,
    streamed: Option<Streamed>,
}

/// What the reading of an object stream came to.
#[derive(Debug, Clone, Copy)]
struct Streamed {
    bytes: u64,
    took: Duration,
    /// Whether the carrier met the end of the stream.
    ended: bool,
}

impl<'t, 'p> Observed<'t, 'p> {
    pub(crate) fn new(inner: &'t mut dyn Transport, progress: &'p mut dyn Progress) -> Self {
        Self {
            inner,
            progress,
            streamed: None,
        }
    }

    /// Tells the end of the stream of a fetch that came to `result`, if a stream was opened.
    pub(crate) fn finish_fetch<T>(self, result: &Result<T, FetchError>) {
        let failed = result.as_ref().err().is_some_and(failed_in_stream);
        self.finish(failed);
    }

    /// As [`Observed::finish_fetch`], for a clone.
    pub(crate) fn finish_clone<T>(self, result: &Result<T, CloneError>) {
        let failed = match result {
            Err(CloneError::Before(error)) => failed_in_stream(error),
            Err(CloneError::After { source, .. }) => failed_in_stream(source),
            // An init that failed opened no stream.
            Ok(_) | Err(_) => false,
        };
        self.finish(failed);
    }

    fn finish(self, failed: bool) {
        report(self.progress, self.streamed, failed);
    }
}

/// Tells `progress` the end of the stream `streamed`, if there was one, of an operation that
/// `failed` in the stream or not: whole if the carrier met its end and the core took it.
fn report(progress: &mut dyn Progress, streamed: Option<Streamed>, failed: bool) {
    if let Some(streamed) = streamed {
        progress.received(streamed.bytes, streamed.took, streamed.ended && !failed);
    }
}

/// Whether `error` is a failure of the object stream: of its carrier, of its content, or of the
/// store that it is written to ([`FetchError::Receive`]). A failure of the request itself opened
/// no stream, and the steps after it fail with other errors.
fn failed_in_stream(error: &FetchError) -> bool {
    matches!(error, FetchError::Receive(_))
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
                answered: Instant::now(),
                progress: &mut *self.progress,
                streamed: &mut self.streamed,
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

/// The body of the answer to a fetch, which counts what the core reads of it and, when it is
/// dropped, keeps the total, the time since the answer, and whether the carrier met its end. The
/// core reads the end of the stream before it takes the stream as complete, so a body dropped
/// before is one left early; one that met its end may still be cut off inside an object, which
/// only the result of the core tells.
struct Counted<'b, 'p> {
    inner: Body<'b>,
    bytes: u64,
    ended: bool,
    answered: Instant,
    progress: &'p mut dyn Progress,
    streamed: &'p mut Option<Streamed>,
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
        *self.streamed = Some(Streamed {
            bytes: self.bytes,
            took: self.answered.elapsed(),
            ended: self.ended,
        });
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

        fn received(&mut self, bytes: u64, _took: Duration, whole: bool) {
            self.0.push(format!("received {bytes} whole={whole}"));
        }
    }

    /// Reads `content` through a [`Counted`] with `read`, and returns what it heard and kept.
    fn counted(
        content: &'static [u8],
        read: impl FnOnce(&mut Counted<'_, '_>),
    ) -> (Vec<String>, Streamed) {
        let mut heard = Heard::default();
        let mut streamed = None;
        {
            let mut body = Counted {
                inner: Box::new(content),
                bytes: 0,
                ended: false,
                answered: Instant::now(),
                progress: &mut heard,
                streamed: &mut streamed,
            };
            read(&mut body);
        }
        (
            heard.0,
            streamed.expect("a dropped body keeps what it read"),
        )
    }

    #[test]
    fn a_counted_body_reports_every_read_and_consume_and_keeps_the_total() {
        let (heard, streamed) = counted(b"abcdefgh", |body| {
            let mut first = [0; 3];
            body.read_exact(&mut first).unwrap();
            assert_eq!(body.fill_buf().unwrap(), b"defgh");
            body.consume(2);
            let mut rest = Vec::new();
            body.read_to_end(&mut rest).unwrap();
            assert_eq!(rest, b"fgh");
        });
        assert_eq!(heard, ["receiving 3", "receiving 5", "receiving 8"]);
        assert_eq!((streamed.bytes, streamed.ended), (8, true));
    }

    #[test]
    fn a_body_dropped_before_its_end_keeps_what_was_read_and_no_end() {
        let (heard, streamed) = counted(b"abcdefgh", |body| {
            body.consume(0);
            let mut two = [0; 2];
            body.read_exact(&mut two).unwrap();
        });
        assert_eq!(heard, ["receiving 2"]);
        assert_eq!((streamed.bytes, streamed.ended), (2, false));
    }

    #[test]
    fn a_body_whose_end_is_met_by_fill_buf_has_ended() {
        let (_, streamed) = counted(b"ab", |body| {
            body.consume(2);
            assert!(body.fill_buf().unwrap().is_empty());
        });
        assert_eq!((streamed.bytes, streamed.ended), (2, true));
    }

    #[test]
    fn a_stream_is_whole_only_if_it_ended_and_the_core_took_it() {
        let streamed = |ended| {
            Some(Streamed {
                bytes: 5,
                took: Duration::ZERO,
                ended,
            })
        };
        let mut heard = Heard::default();
        report(&mut heard, streamed(true), false);
        // Cut off inside an object: the carrier met its end, and the core refused the stream.
        report(&mut heard, streamed(true), true);
        report(&mut heard, streamed(false), true);
        // No stream was opened: a fetch with nothing new, or one that failed before.
        report(&mut heard, None, true);
        assert_eq!(
            heard.0,
            [
                "received 5 whole=true",
                "received 5 whole=false",
                "received 5 whole=false"
            ]
        );
    }
}
