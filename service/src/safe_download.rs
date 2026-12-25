//! Downloads a file from an address that someone else chose, without letting it reach into private networks.

use std::error::Error;
use std::fmt;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use reqwest::dns::{Addrs, Name, Resolve, Resolving};
use reqwest::header::CONTENT_TYPE;
use reqwest::redirect::Policy;
use reqwest::{Client, Response, Url};
use tokio::fs::File;
use tokio::io::AsyncWriteExt;

use crate::download_file_service::{DownloadResult, get_name_and_source};
use crate::service_error::ServiceError;
use crate::util::{cleanse_evil_from_name, prettify_file_name};

/// Files that can be imported when they come from outside. A zip is unpacked.
pub const MODEL_FILE_TYPES: [&str; 7] = ["stl", "obj", "step", "stp", "3mf", "gcode", "zip"];

const MAX_REDIRECTS: usize = 5;
const MAX_DOWNLOAD_BYTES: u64 = 2 * 1024 * 1024 * 1024;
const CONNECT_TIMEOUT: Duration = Duration::from_secs(15);
const IDLE_TIMEOUT: Duration = Duration::from_secs(60);
const TOTAL_TIMEOUT: Duration = Duration::from_secs(30 * 60);

const MAX_STEM_BYTES: usize = 150;
const RESERVED_WINDOWS_NAMES: [&str; 6] = ["con", "prn", "aux", "nul", "com", "lpt"];

/// Downloads a model file into `folder`, which the caller has to clean up, also when this fails.
///
/// Only http(s) addresses on the public internet are allowed. This also counts for every redirect, and is checked on
/// the exact addresses that are connected to. `allow_private` turns off only this check.
///
/// The message inside `ServiceError::InternalError` is written for the user.
pub async fn download_public_file(url: &str, allow_private: bool, folder: &Path) -> Result<DownloadResult, ServiceError>
{
    if allow_private {
        download_file_from(url, |_| true, folder).await
    } else {
        download_file_from(url, is_public_address, folder).await
    }
}

/// The same as `download_public_file`, with another rule for which addresses can be connected to.
pub async fn download_file_from(url: &str, is_allowed: fn(IpAddr) -> bool, folder: &Path) -> Result<DownloadResult, ServiceError>
{
    let url = url.trim();
    let parsed_url = Url::parse(url)
        .map_err(|_| refused("This is not a valid URL. It must start with http:// or https://"))?;
    check_url(&parsed_url, is_allowed).map_err(|e| refused(e.0))?;

    let mut response = create_client(is_allowed)?.get(parsed_url.clone()).send().await.map_err(explain)?;

    if !response.status().is_success() {
        return Err(refused(format!("The website answered with an error: {}", response.status())));
    }

    let (name, source_uri) = get_name_and_source(url, None, &response);
    let name = [Some(name.as_str()), last_segment(&parsed_url), last_segment(response.url())]
        .into_iter()
        .flatten()
        .find_map(|name| model_file_name(&urlencoding::decode(name).unwrap_or(name.into())));

    let name = match name {
        Some(name) if !is_web_page(&response) => name,
        _ => return Err(not_a_model()),
    };

    if response.content_length().is_some_and(|length| length > MAX_DOWNLOAD_BYTES) {
        return Err(too_large());
    }

    let path = folder.join(name);
    let mut file = File::create(&path).await?;
    let mut size = 0;
    let mut start: Vec<u8> = Vec::new();

    while let Some(chunk) = response.chunk().await.map_err(explain)? {
        size += chunk.len() as u64;

        if size > MAX_DOWNLOAD_BYTES {
            return Err(too_large());
        }

        if start.len() < 512 {
            start.extend(chunk.iter().take(512));
        }

        file.write_all(&chunk).await?;
    }

    file.flush().await?;

    if size == 0 {
        return Err(refused("The file at this URL is empty"));
    }

    // Login and error pages are sometimes sent as if they are the file
    let start = String::from_utf8_lossy(&start).trim_start_matches('\u{feff}').trim_start().to_lowercase();

    if start.starts_with("<!doctype html") || start.starts_with("<html") {
        return Err(not_a_model());
    }

    Ok(DownloadResult {
        path: path.to_string_lossy().into_owned(),
        source_uri,
    })
}

/// Turns the name someone else gave to a file into one that is safe to create in a folder.
/// Returns None if this is not the name of a model file.
pub fn model_file_name(name: &str) -> Option<String>
{
    let name = name.rsplit(['/', '\\']).next()?;
    let (stem, extension) = name.rsplit_once('.')?;
    let extension = extension.trim().to_lowercase();

    if !MODEL_FILE_TYPES.contains(&extension.as_str()) {
        return None;
    }

    let stem = clean_stem(stem);

    let name = format!("{}.{}", stem, extension);

    // This becomes the name of the model
    (!prettify_file_name(&PathBuf::from(&name), false).is_empty() && !stem.is_empty()).then_some(name)
}

/// Turns any text into a name that is safe to create a file with, without an extension.
pub fn safe_file_stem(name: &str) -> String
{
    let stem = clean_stem(name);

    if stem.is_empty() { String::from("model") } else { stem }
}

/// May return an empty string.
fn clean_stem(name: &str) -> String
{
    let name: String = name.chars().filter(|c| !c.is_control()).collect();
    let mut stem = cleanse_evil_from_name(&name).trim_matches(|c: char| c == '.' || c.is_whitespace()).to_string();

    while stem.len() > MAX_STEM_BYTES {
        stem.pop();
    }

    // Windows opens a device for names like NUL.stl and COM1.stl
    let device = stem.split('.').next().unwrap_or_default().trim().to_lowercase();
    if RESERVED_WINDOWS_NAMES.contains(&device.trim_end_matches(|c: char| c.is_numeric())) {
        stem.insert(0, '_');
    }

    stem
}

/// Whether this address is on the public internet, and not a local network, this computer or a service of the hosting provider.
pub fn is_public_address(address: IpAddr) -> bool
{
    match address {
        IpAddr::V4(address) => is_public_v4(address),
        IpAddr::V6(address) => is_public_v6(address),
    }
}

fn is_public_v4(address: Ipv4Addr) -> bool
{
    let [a, b, c, _] = address.octets();

    !(address.is_private()
        || address.is_loopback()
        || address.is_link_local()
        || address.is_documentation()
        || a == 0
        // Shared by customers of one provider
        || (a == 100 && (64..128).contains(&b))
        || (a == 192 && b == 0 && c == 0)
        // Relays from IPv4 to IPv6
        || (a == 192 && b == 88 && c == 99)
        // Benchmarks
        || (a == 198 && (b == 18 || b == 19))
        // Multicast, reserved and broadcast
        || a >= 224
        // Azure's metadata service, the only one on a public address
        || address == Ipv4Addr::new(168, 63, 129, 16))
}

fn is_public_v6(address: Ipv6Addr) -> bool
{
    if let Some(address) = address.to_ipv4_mapped() {
        return is_public_v4(address);
    }

    let [a, b, c, d, e, f, g, h] = address.segments();

    // NAT64: networks with only IPv6 reach all of IPv4 through this
    if [a, b, c, d, e, f] == [0x64, 0xff9b, 0, 0, 0, 0] {
        let [[a, b], [c, d]] = [g.to_be_bytes(), h.to_be_bytes()];
        return is_public_v4(Ipv4Addr::new(a, b, c, d));
    }

    // Everything in use on the internet is in 2000::/3. The rest is local, multicast or reserved
    (0x2000..0x4000).contains(&a)
        // Special purposes, like Teredo tunnels to an IPv4 address
        && !(a == 0x2001 && b < 0x200)
        // Documentation
        && !(a == 0x2001 && b == 0xdb8)
        && !(a == 0x3fff && b < 0x1000)
        // 6to4 tunnels to an IPv4 address. No longer in use
        && a != 0x2002
}

/// Why an address isn't allowed. Can be found back inside the errors of reqwest.
#[derive(Debug)]
struct Refused(&'static str);

impl fmt::Display for Refused {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result
    {
        f.write_str(self.0)
    }
}

impl Error for Refused {}

const PRIVATE_ADDRESS: Refused = Refused("This URL leads to a private network, and downloading from those is not allowed");

fn check_url(url: &Url, is_allowed: fn(IpAddr) -> bool) -> Result<(), Refused>
{
    if !matches!(url.scheme(), "http" | "https") {
        return Err(Refused("Only http:// and https:// URLs can be downloaded"));
    }

    if !url.username().is_empty() || url.password().is_some() {
        return Err(Refused("URLs with a username or password in them can't be downloaded"));
    }

    // IP addresses are not looked up, so the resolver won't see them
    let host = url.host_str().unwrap_or_default().trim_start_matches('[').trim_end_matches(']');

    match host.parse::<IpAddr>() {
        Ok(address) if !is_allowed(address) => Err(PRIVATE_ADDRESS),
        _ => Ok(()),
    }
}

/// The client only connects to addresses this returns, so these can't change after the check.
struct CheckedResolver(fn(IpAddr) -> bool);

impl Resolve for CheckedResolver {
    fn resolve(&self, name: Name) -> Resolving
    {
        let is_allowed = self.0;

        Box::pin(async move {
            let found: Vec<SocketAddr> = tokio::net::lookup_host((name.as_str(), 0)).await?.collect();
            let allowed: Vec<SocketAddr> = found.iter().copied().filter(|address| is_allowed(address.ip())).collect();

            if allowed.is_empty() && !found.is_empty() {
                return Err(PRIVATE_ADDRESS.into());
            }

            Ok(Box::new(allowed.into_iter()) as Addrs)
        })
    }
}

fn create_client(is_allowed: fn(IpAddr) -> bool) -> Result<Client, ServiceError>
{
    let redirects = Policy::custom(move |attempt| {
        if attempt.previous().len() > MAX_REDIRECTS {
            return attempt.error(Refused("This URL redirects too many times"));
        }

        match check_url(attempt.url(), is_allowed) {
            Ok(()) => attempt.follow(),
            Err(e) => attempt.error(e),
        }
    });

    Ok(Client::builder()
        // A proxy would look up and connect to the address itself, without the checks here
        .no_proxy()
        .dns_resolver(Arc::new(CheckedResolver(is_allowed)))
        .redirect(redirects)
        .referer(false)
        .connect_timeout(CONNECT_TIMEOUT)
        .read_timeout(IDLE_TIMEOUT)
        .timeout(TOTAL_TIMEOUT)
        .build()?)
}

fn explain(error: reqwest::Error) -> ServiceError
{
    let mut source = error.source();

    while let Some(inner) = source {
        if let Some(reason) = inner.downcast_ref::<Refused>() {
            return refused(reason.0);
        }

        source = inner.source();
    }

    // URLs can contain secrets, and errors are logged
    ServiceError::DownloadError(error.without_url())
}

fn last_segment(url: &Url) -> Option<&str>
{
    url.path_segments()?.next_back()
}

fn is_web_page(response: &Response) -> bool
{
    response
        .headers()
        .get(CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .map(|value| value.trim().to_lowercase())
        .is_some_and(|value| value.starts_with("text/html") || value.starts_with("application/xhtml"))
}

fn refused(message: impl Into<String>) -> ServiceError
{
    ServiceError::InternalError(message.into())
}

fn not_a_model() -> ServiceError
{
    refused(format!(
        "This URL leads to a web page or something else that is not a model file. Give a link that directly downloads one of these: {}",
        MODEL_FILE_TYPES.join(", ")
    ))
}

fn too_large() -> ServiceError
{
    refused("This file is too large. The limit is 2 GiB")
}
