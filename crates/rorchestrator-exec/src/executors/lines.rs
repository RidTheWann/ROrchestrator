//! Rewrites an answer that comes as one JSON value per line.

use crate::http::Body;
use bytes::Bytes;
use futures_util::{StreamExt, stream};

/// The complete lines in `buffer`; the rest stays there.
pub fn take_lines(buffer: &mut Vec<u8>) -> Vec<String> {
    let Some(end) = buffer.iter().rposition(|b| *b == b'\n') else { return Vec::new() };
    let lines: Vec<u8> = buffer.drain(..=end).collect();
    String::from_utf8_lossy(&lines).lines().map(str::to_string).collect()
}

/// `convert` is given every line and at last `None`, and appends what the
/// client gets. Its error ends the answer.
pub fn rewrite<F>(body: Body, convert: F) -> Body
where
    F: FnMut(Option<&str>, &mut Vec<u8>) -> Result<(), String> + Send + 'static,
{
    stream::unfold(Some((body, Vec::new(), convert)), |state| async move {
        let (mut body, mut buffer, mut convert) = state?;
        let mut out = Vec::new();
        loop {
            let next = body.next().await;
            let ended = next.is_none();
            let result = match next {
                Some(Ok(bytes)) => {
                    buffer.extend_from_slice(&bytes);
                    take_lines(&mut buffer).iter().try_for_each(|line| convert(Some(line), &mut out))
                }
                Some(Err(e)) => Err(e),
                None => convert(Some(&String::from_utf8_lossy(&buffer)), &mut out)
                    .and_then(|()| convert(None, &mut out)),
            };
            match result {
                Err(e) if out.is_empty() => return Some((Err(e), None)),
                // The client gets what came before the error first.
                Err(e) => body = stream::iter([Err(e)]).boxed(),
                Ok(()) if ended => return Some((Ok(Bytes::from(out)), None)),
                Ok(()) if out.is_empty() => continue,
                Ok(()) => {}
            }
            return Some((Ok(Bytes::from(out)), Some((body, buffer, convert))));
        }
    })
    .boxed()
}
