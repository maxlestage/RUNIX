//! The part of a file a request asks for (`Range: bytes=FROM-`): a download that was cut goes
//! on from there, whatever the file is (an artifact, a package, a layer of an image, a
//! deliverable). For every answer that is a file: neither a page nor JSON, its size known.

use axum::body::{Body, Bytes};
use axum::extract::Request;
use axum::http::{HeaderMap, HeaderValue, Method, StatusCode, header};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use futures_util::StreamExt;

/// The bytes asked for: from one to another, or the last ones.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Asked {
    From(u64, Option<u64>),
    Last(u64),
}

/// The one part a request asks for; none for several, and for what is no part.
fn asked(headers: &HeaderMap) -> Option<Asked> {
    let range = headers.get(header::RANGE)?.to_str().ok()?;
    let (from, to) = range.trim().strip_prefix("bytes=")?.split_once('-')?;
    let number = |text: &str| text.trim().parse::<u64>().ok();
    if from.trim().is_empty() {
        return Some(Asked::Last(number(to)?));
    }
    let from = number(from)?;
    if to.trim().is_empty() {
        return Some(Asked::From(from, None));
    }
    let to = number(to)?;
    (from <= to).then_some(Asked::From(from, Some(to)))
}

impl Asked {
    /// The first byte and the one after the last, of a file of `size`; none past its end.
    fn of(self, size: u64) -> Option<(u64, u64)> {
        let (from, to) = match self {
            Asked::From(from, to) => (from, to.map_or(size, |to| to.saturating_add(1).min(size))),
            Asked::Last(last) => (size.saturating_sub(last), size),
        };
        (from < to).then_some((from, to))
    }
}

/// The size of the file an answer is; none for what is not one.
fn file(answer: &Response) -> Option<u64> {
    let headers = answer.headers();
    let kind = headers.get(header::CONTENT_TYPE)?.to_str().ok()?;
    if answer.status() != StatusCode::OK
        || headers.contains_key(header::CONTENT_ENCODING)
        || kind.starts_with("text/html")
        || kind.starts_with("application/json")
    {
        return None;
    }
    headers
        .get(header::CONTENT_LENGTH)?
        .to_str()
        .ok()?
        .parse()
        .ok()
}

/// The bytes `from` to `to` (not included) of a body.
fn part(body: Body, from: u64, to: u64) -> Body {
    let stream = body.into_data_stream();
    Body::from_stream(futures_util::stream::unfold(
        (stream, from, to - from),
        |(mut stream, mut skip, left)| async move {
            if left == 0 {
                return None;
            }
            loop {
                let mut bytes: Bytes = match stream.next().await? {
                    Ok(bytes) => bytes,
                    Err(e) => return Some((Err(e), (stream, 0, 0))),
                };
                let over = skip.min(bytes.len() as u64);
                skip -= over;
                let mut bytes = bytes.split_off(over as usize);
                if bytes.is_empty() {
                    continue;
                }
                bytes.truncate(usize::try_from(left).unwrap_or(usize::MAX));
                let left = left - bytes.len() as u64;
                return Some((Ok(bytes), (stream, skip, left)));
            }
        },
    ))
}

/// Answers with the part of a file that is asked for, when it is one.
pub(crate) async fn served(mut request: Request, next: Next) -> Response {
    let get = request.method() == Method::GET;
    let head = request.method() == Method::HEAD;
    // A part is of this very file, for whoever says which one it began with.
    let same = request.headers().get(header::IF_RANGE).cloned();
    let asked = asked(request.headers()).filter(|_| get);
    if asked.is_some() {
        // Its bytes are counted as they are.
        request.headers_mut().remove(header::ACCEPT_ENCODING);
    }
    let mut answer = next.run(request).await;
    if !get && !head {
        return answer;
    }
    let Some(size) = file(&answer) else {
        return answer;
    };
    answer
        .headers_mut()
        .insert(header::ACCEPT_RANGES, HeaderValue::from_static("bytes"));
    let Some(asked) = asked else {
        return answer;
    };
    if same.is_some() && same.as_ref() != answer.headers().get(header::ETAG) {
        return answer;
    }
    let of = |part: String| HeaderValue::from_str(&format!("bytes {part}/{size}")).ok();
    let Some((from, to)) = asked.of(size) else {
        let mut none = StatusCode::RANGE_NOT_SATISFIABLE.into_response();
        if let Some(of) = of("*".into()) {
            none.headers_mut().insert(header::CONTENT_RANGE, of);
        }
        return none;
    };
    let (mut parts, body) = answer.into_parts();
    parts.status = StatusCode::PARTIAL_CONTENT;
    let headers = &mut parts.headers;
    headers.insert(header::CONTENT_LENGTH, HeaderValue::from(to - from));
    if let Some(of) = of(format!("{from}-{}", to - 1)) {
        headers.insert(header::CONTENT_RANGE, of);
    }
    Response::from_parts(parts, part(body, from, to))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn one_part_is_understood_and_several_are_not() {
        let part = |range: &str| {
            let mut headers = HeaderMap::new();
            headers.insert(header::RANGE, HeaderValue::from_str(range).unwrap());
            asked(&headers).map(|a| a.of(10))
        };
        assert_eq!(part("bytes=3-"), Some(Some((3, 10))));
        assert_eq!(part("bytes=3-3"), Some(Some((3, 4))));
        assert_eq!(part("bytes=0-99"), Some(Some((0, 10))));
        assert_eq!(part("bytes=-4"), Some(Some((6, 10))));
        assert_eq!(part("bytes=-40"), Some(Some((0, 10))));
        for past in ["bytes=10-", "bytes=-0", "bytes=18446744073709551615-"] {
            assert_eq!(part(past), Some(None), "{past}");
        }
        for whole in [
            "bytes=0-1,4-5",
            "bytes=5-3",
            "bytes=a-",
            "lines=1-2",
            "bytes=",
            "bytes=-",
        ] {
            assert_eq!(part(whole), None, "{whole}");
        }
    }

    #[tokio::test]
    async fn the_bytes_of_a_part_come_whatever_pieces_they_come_in() {
        for size in 1..5 {
            let pieces: Vec<_> = b"0123456789"
                .chunks(size)
                .map(|piece| Ok::<_, std::io::Error>(Bytes::copy_from_slice(piece)))
                .collect();
            let body = Body::from_stream(futures_util::stream::iter(pieces));
            let got = axum::body::to_bytes(part(body, 3, 8), 100).await.unwrap();
            assert_eq!(&got[..], b"34567");
        }
    }
}
