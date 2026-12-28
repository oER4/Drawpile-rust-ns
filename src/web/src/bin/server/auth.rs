// SPDX-License-Identifier: GPL-3.0-or-later
//! NeoShowcase must overwrite X-Forwarded-User and be the only ingress.
use super::{Digest, HeaderMap, IntoResponse, Response, Server, Sha256, StatusCode, get, header};
use axum::{Extension, extract::Request, middleware::Next, response::Html, routing::MethodRouter};
use std::{io, path::Path, sync::Arc};

pub(super) fn hard_enabled() -> io::Result<bool> {
    match super::setting("AUTH") {
        Some(mode) if mode == "hard" => Ok(true),
        Some(mode) if mode != "local" => Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "RUSTCANV_AUTH must be hard or local",
        )),
        _ => Ok(false),
    }
}

#[derive(Clone)]
pub(super) struct Member(String);

impl Member {
    fn read(headers: &HeaderMap) -> Option<Self> {
        let mut values = headers.get_all("x-forwarded-user").iter();
        let name = values.next()?.to_str().ok()?;
        // This value is also inserted into a quoted HTML attribute.
        (values.next().is_none()
            && (1..=32).contains(&name.len())
            && name
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_')))
        .then(|| Self(name.to_owned()))
    }

    pub(super) fn identity(&self, room: &str) -> (String, u64) {
        // The hello pins the account across reconnects. Only the authenticated
        // header determines the owner, never a browser-supplied key.
        let hello = format!("traq:{}", self.0);
        // Fixed v1 storage namespace. Changing it would orphan persisted layers.
        let hash = Sha256::digest(format!("drawpile:hard:v1\0{room}\0{}", self.0));
        (
            hello,
            u64::from_le_bytes(hash[..8].try_into().unwrap()).max(1),
        )
    }
}

pub(super) async fn require_member(mut request: Request, next: Next) -> Response {
    let Some(member) = Member::read(request.headers()) else {
        return (
            StatusCode::UNAUTHORIZED,
            [(header::CACHE_CONTROL, "no-store")],
        )
            .into_response();
    };
    request.extensions_mut().insert(member);
    next.run(request).await
}

// Keep the anonymous page and the large shared assets on the normal ETag path.
pub(super) fn index(dist: &Path) -> io::Result<MethodRouter<Server>> {
    let page: Arc<str> = std::fs::read_to_string(dist.join("index.html"))?.into();
    let marker = r#"data-traq="""#;
    if !page.contains(marker) {
        return Err(io::Error::other(
            "rebuild dist for NeoShowcase authentication",
        ));
    }
    Ok(get(
        move |Extension(member): Extension<Member>| async move {
            let html = page.replacen(marker, &format!(r#"data-traq="{}""#, member.0), 1);
            (
                [
                    ("cache-control", "private, no-store"),
                    ("cross-origin-opener-policy", "same-origin"),
                    ("cross-origin-embedder-policy", "require-corp"),
                ],
                Html(html),
            )
        },
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn preserves_v1_layer_owners() {
        assert_eq!(
            Member("Alice_1".into()).identity("test").1,
            11827675796711283370
        );
    }

    #[test]
    fn only_one_unambiguous_proxy_identity() {
        let mut headers = HeaderMap::new();
        headers.insert("x-showcase-user", "ignored".parse().unwrap());
        assert!(Member::read(&headers).is_none());
        for value in [
            "",
            "a,b",
            "a b",
            "../x",
            "x\"onclick",
            "a@b",
            "123456789012345678901234567890123",
        ] {
            headers.insert("x-forwarded-user", value.parse().unwrap());
            assert!(Member::read(&headers).is_none());
        }
        headers.insert("x-forwarded-user", "Ab_1-x".parse().unwrap());
        let member = Member::read(&headers).unwrap();
        assert_eq!(member.identity("room").0, "traq:Ab_1-x");
        assert_ne!(member.identity("room").1, member.identity("other").1);
        headers.append("x-forwarded-user", "Ab_1-x".parse().unwrap());
        assert!(Member::read(&headers).is_none());
    }
}
