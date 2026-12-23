use std::{net::Ipv6Addr, sync::Arc};

use axum::{
    extract::{Request, State},
    http::{
        HeaderMap, StatusCode, Uri,
        header::{AUTHORIZATION, HOST, WWW_AUTHENTICATE},
    },
    middleware::Next,
    response::{IntoResponse, Response},
};
use db::mcp_token_db;

use crate::{Shared, access::McpCaller};

const MAX_HOST_LENGTH: usize = 255;

/// Refuses every request once the host is stopping. Covers all routes, also those that need no token.
pub(crate) async fn refuse_after_cancel(State(shared): State<Arc<Shared>>, request: Request, next: Next) -> Response
{
    if shared.options.cancel.is_cancelled() {
        return (StatusCode::SERVICE_UNAVAILABLE, "The MCP server is stopping").into_response();
    }

    next.run(request).await
}

/// Only lets requests with a valid access token through, and attaches the `McpCaller` to them.
pub(crate) async fn require_token(State(shared): State<Arc<Shared>>, mut request: Request, next: Next) -> Response
{
    let Some(token) = bearer_token(request.headers()) else {
        return unauthorized();
    };

    let app_state = shared.host.app_state();

    let (user, access) = match mcp_token_db::authenticate(&app_state.db, token).await {
        Ok(Some(authenticated)) => authenticated,
        Ok(None) => return unauthorized(),
        Err(e) => {
            eprintln!("Failed to check MCP token: {:?}", e);
            return StatusCode::INTERNAL_SERVER_ERROR.into_response();
        }
    };

    let base_url = base_url(shared.options.public_url.as_deref(), request.uri(), request.headers());

    // The token has done its job. Tools and log messages have no use for it
    request.headers_mut().remove(AUTHORIZATION);
    request.extensions_mut().insert(McpCaller { user, access, base_url });

    next.run(request).await
}

// The same answer for every reason, so that it reveals nothing about which tokens exist
fn unauthorized() -> Response
{
    (
        StatusCode::UNAUTHORIZED,
        [(WWW_AUTHENTICATE, "Bearer")],
        "A valid access token is required",
    )
        .into_response()
}

fn bearer_token(headers: &HeaderMap) -> Option<&str>
{
    let mut values = headers.get_all(AUTHORIZATION).iter();
    let value = values.next()?.to_str().ok()?;

    if values.next().is_some() {
        return None;
    }

    let (scheme, token) = value.split_once(' ')?;
    let token = token.trim();

    (scheme.eq_ignore_ascii_case("bearer") && !token.is_empty()).then_some(token)
}

/// Returns the URL without trailing slashes, or None if it can't be used. Paths are added to it,
/// and tools put it inside a quoted shell command.
pub(crate) fn check_public_url(url: &str) -> Option<String>
{
    let url = url.trim();

    if url.is_empty() {
        return None;
    }

    if !is_public_url(url) {
        // The URL itself is left out as it might contain a password
        eprintln!("Ignoring the public URL of the MCP server: it must be an http(s) address like https://models.example.com");
        return None;
    }

    Some(url.trim_end_matches('/').to_string())
}

fn is_public_url(url: &str) -> bool
{
    // Printable ASCII only, which also rules out whitespace and control characters
    let safe = url.bytes().all(|b| b.is_ascii_graphic() && !b"\"'`$\\?#".contains(&b));

    safe && url.parse::<Uri>().is_ok_and(|uri| {
        matches!(uri.scheme_str(), Some("http" | "https"))
            && uri.authority().is_some_and(|authority| is_host(authority.as_str()))
    })
}

// Headers come from the client and end up in tool output, so only plain hosts and http(s) are accepted
fn base_url(public_url: Option<&str>, uri: &Uri, headers: &HeaderMap) -> String
{
    if let Some(url) = public_url {
        return url.to_string();
    }

    let scheme = first_value(headers, "x-forwarded-proto")
        .map(|scheme| scheme.to_ascii_lowercase())
        .filter(|scheme| scheme == "http" || scheme == "https")
        .unwrap_or_else(|| String::from("http"));

    let host = first_value(headers, "x-forwarded-host")
        .filter(|host| is_host(host))
        .or_else(|| first_value(headers, HOST.as_str()).filter(|host| is_host(host)))
        .or_else(|| uri.authority().map(|authority| authority.as_str()).filter(|host| is_host(host)))
        .unwrap_or("localhost");

    format!("{}://{}", scheme, host)
}

// Proxies append to forwarded headers, so the first value is the one closest to the client
fn first_value<'a>(headers: &'a HeaderMap, name: &str) -> Option<&'a str>
{
    headers.get(name)?.to_str().ok()?.split(',').next().map(|value| value.trim())
}

/// Whether this is a hostname or IP address, optionally followed by a port, and nothing else
fn is_host(value: &str) -> bool
{
    if value.len() > MAX_HOST_LENGTH {
        return false;
    }

    let (valid_host, port) = match value.strip_prefix('[') {
        Some(rest) => match rest.split_once(']') {
            Some((address, port)) => (address.parse::<Ipv6Addr>().is_ok(), port),
            None => return false,
        },
        None => {
            let (host, port) = value.split_at(value.find(':').unwrap_or(value.len()));
            let valid = !host.is_empty() && host.bytes().all(|b| b.is_ascii_alphanumeric() || b"-._".contains(&b));
            (valid, port)
        }
    };

    let valid_port = port.is_empty()
        || port
            .strip_prefix(':')
            .is_some_and(|port| port.bytes().all(|b| b.is_ascii_digit()) && port.parse::<u16>().is_ok());

    valid_host && valid_port
}

#[cfg(test)]
mod tests {
    use axum::http::{HeaderName, HeaderValue};

    use super::*;

    fn headers(values: &[(&'static str, &'static str)]) -> HeaderMap
    {
        values
            .iter()
            .map(|(name, value)| (HeaderName::from_static(name), HeaderValue::from_static(value)))
            .collect()
    }

    fn url(public_url: Option<&str>, values: &[(&'static str, &'static str)]) -> String
    {
        base_url(public_url, &Uri::from_static("/mcp"), &headers(values))
    }

    #[test]
    fn bearer_scheme_is_case_insensitive()
    {
        for value in ["Bearer mesh_1", "bearer mesh_1", "BEARER  mesh_1"] {
            assert_eq!(bearer_token(&headers(&[("authorization", value)])), Some("mesh_1"));
        }
    }

    #[test]
    fn malformed_authorization_has_no_token()
    {
        for value in ["", "Bearer", "Bearer ", "mesh_1", "Basic mesh_1", "Bearermesh_1"] {
            assert_eq!(bearer_token(&headers(&[("authorization", value)])), None, "{value}");
        }

        let mut twice = headers(&[("authorization", "Bearer mesh_1")]);
        twice.append(AUTHORIZATION, HeaderValue::from_static("Bearer mesh_2"));
        assert_eq!(bearer_token(&twice), None);
    }

    #[test]
    fn base_url_prefers_public_url_then_forwarded_then_host()
    {
        let all = [
            ("host", "internal:3000"),
            ("x-forwarded-host", "models.example.com"),
            ("x-forwarded-proto", "https"),
        ];

        assert_eq!(url(Some("https://public.example.com/mesh"), &all), "https://public.example.com/mesh");
        assert_eq!(url(None, &all), "https://models.example.com");
        assert_eq!(url(None, &all[..1]), "http://internal:3000");
        assert_eq!(url(None, &[all[0], all[2]]), "https://internal:3000");
        assert_eq!(url(None, &[("host", "[::1]:3000")]), "http://[::1]:3000");
        assert_eq!(url(None, &[("x-forwarded-host", "a.example.com, b.example.com")]), "http://a.example.com");
        assert_eq!(url(None, &[]), "http://localhost");
    }

    #[test]
    fn usable_public_urls_are_kept()
    {
        for (value, expected) in [
            ("https://models.example.com", "https://models.example.com"),
            (" https://models.example.com/ ", "https://models.example.com"),
            ("http://192.168.1.5:3000", "http://192.168.1.5:3000"),
            ("http://[::1]:3000/", "http://[::1]:3000"),
            ("HTTPS://models.example.com/mesh%20organiser//", "HTTPS://models.example.com/mesh%20organiser"),
        ] {
            assert_eq!(check_public_url(value).as_deref(), Some(expected), "{value}");
        }
    }

    #[test]
    fn unusable_public_urls_are_ignored()
    {
        for value in [
            "", "  ", "models.example.com", "/mesh", "//models.example.com", "ftp://models.example.com", "https://",
            "https:///mesh", "https://user:password@models.example.com", "https://a.com:99999", "https://a.com/?a=b",
            "https://a.com/#a", "https://a.com/a b", "https://a.com/\ta", "https://a.com/\na", "https://a.com/\0",
            "https://a.com/\"", "https://a.com/'", "https://a.com/`id`", "https://a.com/$HOME", "https://a.com/\\",
            "https://a.com/é",
        ] {
            assert_eq!(check_public_url(value), None, "{value:?}");
        }
    }

    #[test]
    fn base_url_ignores_values_that_are_not_hosts()
    {
        for host in [
            "evil.com/path", "user@evil.com", "a b", "a\"; rm -rf ~; \"", "$(id)", "a:b", "a:99999", "a:+80", "a:1:2",
            "[::1", "[evil]", "[::1]x", "", ":80", "é.com",
        ] {
            let value = HeaderValue::from_bytes(host.as_bytes()).unwrap();
            let mut headers = headers(&[("host", "good.example.com"), ("x-forwarded-proto", "javascript")]);
            headers.insert("x-forwarded-host", value.clone());
            assert_eq!(base_url(None, &Uri::from_static("/mcp"), &headers), "http://good.example.com", "{host}");

            headers.insert(HOST, value);
            assert_eq!(base_url(None, &Uri::from_static("/mcp"), &headers), "http://localhost", "{host}");
        }
    }
}
