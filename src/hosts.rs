//! Which host names each listener answers to.

use crate::{Forge, transport::TlsName};
use axum::{
    extract::Request,
    http::{HeaderMap, StatusCode as S, request::Parts, uri::Authority},
    middleware::Next,
    response::Response,
};
use std::{collections::HashSet, net::IpAddr};
use tokio_rustls::rustls::pki_types::CertificateDer;

// Names a public web site can't have.
const PRIVATE: [&str; 5] = [".localhost", ".internal", ".local", ".invalid", ".test"];

const UNKNOWN_HOST: &str = "This host name isn't allowed. If it's yours, start Azforge with --allowed-host NAME or set AZFORGE_ALLOWED_HOST.";
const UNKNOWN_ORIGIN: &str = "Requests from this web page aren't allowed. If the page is yours, start Azforge with --allowed-host NAME or set AZFORGE_ALLOWED_HOST.";

#[derive(Default)]
pub struct Names {
    configured: HashSet<String>,
    /// Given with --allowed-host, so web pages from there are welcome too
    explicit: HashSet<String>,
    certificate: Option<CertificateDer<'static>>,
}

fn normal(host: &str) -> String {
    let host = host.trim_start_matches('[').trim_end_matches([']', '.']);
    host.parse::<IpAddr>().map_or_else(
        |_| host.to_ascii_lowercase(),
        |ip| ip.to_canonical().to_string(),
    )
}

fn is_name(host: &str) -> bool {
    host.split('.').all(|label| {
        !label.is_empty()
            && label
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
    })
}

pub fn parse(raw: &str) -> Result<String, &'static str> {
    let host = normal(raw);
    if host.parse::<IpAddr>().is_ok() || is_name(&host) {
        Ok(host)
    } else {
        Err("expected a host name or address without a scheme, port or path")
    }
}

fn of_url(url: &str) -> Option<String> {
    let authority = url.split_once("://")?.1.parse::<Authority>().ok()?;
    Some(normal(authority.host()))
}

fn loopback(host: &str) -> bool {
    host == "localhost"
        || host.ends_with(".localhost")
        || host.parse::<IpAddr>().is_ok_and(|ip| ip.is_loopback())
}

impl Names {
    pub fn new<'a>(
        explicit: Vec<String>,
        tls: &[String],
        urls: impl IntoIterator<Item = &'a String>,
        certificate: Option<CertificateDer<'static>>,
    ) -> Self {
        let mut configured: HashSet<_> = tls.iter().map(|name| normal(name)).collect();
        configured.extend(["github.com", "api.github.com", "dev.azure.com"].map(String::from));
        configured.extend(urls.into_iter().filter_map(|url| of_url(url)));
        Self {
            configured,
            explicit: explicit.into_iter().collect(),
            certificate,
        }
    }

    fn allows(&self, host: &str) -> bool {
        // A web site can point its own name at this machine, but not an address.
        if host.parse::<IpAddr>().is_ok() {
            return true;
        }
        is_name(host)
            && (!host.contains('.')
                || self.configured.contains(host)
                || host
                    .split_once('.')
                    .is_some_and(|(_, rest)| self.configured.contains(&format!("*.{rest}")))
                || self.explicit.contains(host)
                || PRIVATE.iter().any(|suffix| host.ends_with(suffix))
                || self
                    .certificate
                    .as_ref()
                    .is_some_and(|cert| crate::tls::covers(cert, host).is_ok()))
    }
}

/// The one Host of a request and its port, if it has one.
fn requested(headers: &HeaderMap) -> Result<(String, Option<u16>), S> {
    let mut hosts = headers.get_all("host").iter();
    let authority = hosts
        .next()
        .and_then(|h| h.to_str().ok())
        .and_then(|s| s.parse::<Authority>().ok())
        .ok_or(S::BAD_REQUEST)?;
    if hosts.next().is_some() || authority.as_str().contains('@') {
        return Err(S::FORBIDDEN);
    }
    let port = authority.port_u16();
    if port.is_none() && authority.as_str() != authority.host() {
        return Err(S::BAD_REQUEST);
    }
    Ok((normal(authority.host()), port))
}

#[derive(PartialEq)]
struct Origin {
    https: bool,
    host: String,
    port: u16,
}

impl Origin {
    fn new(https: bool, host: String, port: Option<u16>) -> Self {
        let port = port.unwrap_or(if https { 443 } else { 80 });
        Self { https, host, port }
    }

    fn parse(raw: &str) -> Option<Self> {
        let (scheme, rest) = raw.split_once("://")?;
        let https = match scheme {
            "http" => false,
            "https" => true,
            _ => return None,
        };
        let authority = rest.parse::<Authority>().ok()?;
        Some(Self::new(
            https,
            normal(authority.host()),
            authority.port_u16(),
        ))
    }
}

// Git and the SDKs don't send Origin; browsers do.
fn origins_pass(headers: &HeaderMap, allows: impl Fn(&Origin) -> bool) -> bool {
    headers.get_all("origin").iter().all(|raw| {
        raw.to_str()
            .ok()
            .and_then(Origin::parse)
            .is_some_and(|origin| allows(&origin))
    })
}

/// The admin listener is for this machine only.
pub async fn local_admin(request: Request, next: Next) -> Result<Response, S> {
    let local = |host: &str| matches!(host, "localhost" | "127.0.0.1" | "::1");
    let headers = request.headers();
    if !requested(headers).is_ok_and(|(host, _)| local(&host))
        || !origins_pass(headers, |origin| local(&origin.host))
    {
        return Err(S::FORBIDDEN);
    }
    Ok(next.run(request).await)
}

/// The normalized Host of a request this server should answer.
pub fn admit(app: &Forge, request: &Parts) -> Result<String, (S, Option<&'static str>)> {
    let (host, port) = requested(&request.headers).map_err(|status| (status, None))?;
    if request.uri.host().is_some_and(|name| normal(name) != host) {
        return Err((S::BAD_REQUEST, None));
    }
    let own_org = host
        .strip_suffix(".visualstudio.com")
        .is_some_and(|org| app.repos.directory.host_org(org).is_some());
    if !own_org && !app.hosts.allows(&host) {
        return Err((S::FORBIDDEN, Some(UNKNOWN_HOST)));
    }
    let https = request.extensions.get::<TlsName>().is_some();
    let own = Origin::new(https, host, port);
    if !origins_pass(&request.headers, |origin| {
        *origin == own || loopback(&origin.host) || app.hosts.explicit.contains(&origin.host)
    }) {
        return Err((S::FORBIDDEN, Some(UNKNOWN_ORIGIN)));
    }
    Ok(own.host)
}

/// On HTTPS a provider's own names serve only that provider.
pub fn check_provider(app: &Forge, name: &TlsName, host: &str, azure: bool) -> Result<(), S> {
    let is = |url: &str| of_url(url).is_some_and(|name| name == host);
    let wrong_provider = match host {
        "github.com" | "api.github.com" => azure,
        "dev.azure.com" => !azure,
        _ if host.ends_with(".visualstudio.com") => !azure,
        _ if is(&app.git) => false,
        _ => {
            let gh = is(&app.github_public_url) || is(&app.github_api_public_url);
            let az = is(&app.azure_public_url);
            gh != az && az != azure
        }
    };
    if wrong_provider || name.0.as_deref().is_some_and(|name| normal(name) != host) {
        return Err(S::MISDIRECTED_REQUEST);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_private_or_configured_names_are_allowed() {
        let urls = ["https://git.fern.example:8443".to_owned()];
        let names = Names::new(
            vec!["docs.fern.example".into()],
            &["Tls.Fern.Example.".into()],
            &urls,
            None,
        );
        for host in [
            "localhost",
            "app.localhost",
            "LOCALHOST.",
            "127.0.0.1",
            "127.9.9.9",
            "[::1]",
            "[::ffff:127.0.0.1]",
            "172.17.0.2",
            "192.168.1.20",
            "[fd00::2]",
            "azforge",
            "my_service-1",
            "host.docker.internal",
            "host.containers.internal",
            "laptop.local",
            "git.example.invalid",
            "github.com",
            "api.github.com",
            "dev.azure.com",
            "git.fern.example",
            "docs.fern.example",
            "tls.fern.example",
            "203.0.113.5",
            "[2001:db8::1]",
        ] {
            assert!(names.allows(&normal(host)), "{host}");
        }
        for host in [
            "fern.example",
            "other.fern.example",
            "localhost.fern.example",
            "127.0.0.1.fern.example",
            "github.com.fern.example",
            "internal.example",
            "a..local",
            "%6cocalhost.local",
            "",
        ] {
            assert!(!names.allows(&normal(host)), "{host}");
        }
    }

    #[test]
    fn allowed_hosts_are_names_or_addresses_only() {
        assert_eq!(parse("Git.Fern.Example."), Ok("git.fern.example".into()));
        assert_eq!(parse("[2001:DB8::1]"), Ok("2001:db8::1".into()));
        for raw in [
            "",
            "https://fern.example",
            "fern.example:80",
            "fern.example/x",
            "*.example",
            "a b",
        ] {
            assert!(parse(raw).is_err(), "{raw}");
        }
    }
}
