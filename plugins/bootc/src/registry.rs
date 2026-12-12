//! An image's manifest and layers from its registry (OCI distribution API), anonymously or with the bearer token
//! it asks for; everything is checked against its sha256 digest.
use crate::files;
use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec::Vec;
use psboot_json::Json;
use psboot_plugin::{self as host, GetError, Status};

const MANIFESTS: &str = "application/vnd.oci.image.index.v1+json, application/vnd.oci.image.manifest.v1+json, \
application/vnd.docker.distribution.manifest.list.v2+json, application/vnd.docker.distribution.manifest.v2+json";

#[derive(Debug, PartialEq)]
pub struct Ref {
    /// The API's root: https://host/v2/name.
    pub base: String,
    /// A tag or a digest.
    pub reference: String,
}

/// Docker Hub, the registry of names without one, its API's host and the namespace of names without one.
const DOCKER_HUB: &str = "docker.io";
const DOCKER_HUB_API: &str = "registry-1.docker.io";
const OFFICIAL: &str = "library";
const DEFAULT_TAG: &str = "latest";
/// The largest manifest, config or token taken.
const MAX_JSON: u64 = 4 << 20;
const MAX_TOKEN: u64 = 64 << 10;

/// `[http://]registry/name[:tag][@digest]`, as Docker reads one: alpine is docker.io/library/alpine:latest.
/// http:// is for a registry without TLS (one on the LAN).
pub fn parse(s: &str) -> Result<Ref, String> {
    let s = s.trim();
    let (scheme, s) = match s.strip_prefix("http://") {
        Some(rest) => ("http", rest),
        None => ("https", s.strip_prefix("https://").unwrap_or(s)),
    };
    let (name, digest) = s.split_once('@').map_or((s, None), |(n, d)| (n, Some(d)));
    if let Some(d) = digest {
        sha256(d)?;
    }
    let mut parts: Vec<&str> = name.split('/').collect();
    let first = parts[0];
    let registry = if parts.len() > 1 && (first.contains(['.', ':']) || first == "localhost") {
        parts.remove(0)
    } else {
        DOCKER_HUB
    };
    let last = parts.pop().filter(|l| !l.is_empty()).ok_or("no image name")?;
    let (last, tag) = last.split_once(':').unwrap_or((last, DEFAULT_TAG));
    let mut repo: Vec<&str> = parts;
    if registry == DOCKER_HUB && repo.is_empty() {
        repo.push(OFFICIAL);
    }
    repo.push(last);
    let host = if registry == DOCKER_HUB { DOCKER_HUB_API } else { registry };
    Ok(Ref { base: format!("{scheme}://{host}/v2/{}", repo.join("/")), reference: digest.unwrap_or(tag).into() })
}

/// `d` when it is a SHA-256 digest: nothing else could be checked, so any other algorithm is refused.
pub fn sha256(d: &str) -> Result<&str, String> {
    let hex = d.strip_prefix("sha256:").unwrap_or_default();
    if hex.len() == 64 && hex.bytes().all(|c| c.is_ascii_digit() || (b'a'..=b'f').contains(&c)) {
        Ok(d)
    } else {
        Err(format!("{d}: not a sha256 digest"))
    }
}

/// An OCI platform's architecture and variant: amd64, arm64/v8.
pub struct Platform<'a> {
    pub arch: &'a str,
    pub variant: Option<&'a str>,
}

impl Platform<'_> {
    /// Whether an index's platform or an image's config is for it; a variant missing on either side fits, as in
    /// containerd.
    fn fits(&self, p: &Json) -> bool {
        let variant = match (p.str("variant"), self.variant) {
            (Some(a), Some(b)) => a == b,
            _ => true,
        };
        p.str("architecture") == Some(self.arch) && variant
    }
}

impl core::fmt::Display for Platform<'_> {
    fn fmt(&self, f: &mut core::fmt::Formatter) -> core::fmt::Result {
        match self.variant {
            Some(v) => write!(f, "{}/{v}", self.arch),
            None => f.write_str(self.arch),
        }
    }
}

pub struct Layer {
    pub digest: String,
    pub size: u64,
    pub media: String,
}

pub struct Client {
    pub r: Ref,
    token: Option<String>,
}

/// The value of `k` in a Bearer challenge: `Bearer realm="...",service="...",scope="..."`.
fn param(c: &str, k: &str) -> Option<String> {
    let (scheme, mut rest) = c.trim_start().split_once(' ')?;
    if !scheme.eq_ignore_ascii_case("Bearer") {
        return None;
    }
    loop {
        let (key, value) = rest.trim_start_matches([',', ' ']).split_once('=')?;
        let (v, after) = match value.strip_prefix('"') {
            Some(q) => q.split_once('"')?,
            None => value.split_at(value.find(',').unwrap_or(value.len())),
        };
        if key.trim_end().eq_ignore_ascii_case(k) {
            return Some(v.to_string());
        }
        rest = after;
    }
}

/// `get` with `token`, logged in again once when the registry turns it away: a pull token can run out before the
/// pull ends.
fn authorized(
    url: &str,
    token: &mut Option<String>,
    get: &mut dyn FnMut(Option<&str>) -> Result<u64, GetError>,
    login: &mut dyn FnMut(&str) -> Result<String, String>,
) -> Result<u64, String> {
    let mut renewed = false;
    loop {
        match get(token.as_deref()) {
            Err(GetError::Status(Status { code: 401, authenticate: Some(c) })) if !renewed => {
                *token = Some(login(&c)?);
                renewed = true;
            }
            r => return r.map_err(|e| format!("{url}: {e}")),
        }
    }
}

/// A token for an anonymous pull from the registry at `base`, from where the challenge `c` says.
fn login(base: &str, c: &str) -> Result<String, String> {
    let realm = param(c, "realm").ok_or_else(|| format!("the registry asks for {c}"))?;
    if base.starts_with("https://") && !realm.starts_with("https://") {
        return Err(format!("the registry's token server {realm} is not https:// as it is"));
    }
    let mut url = realm.clone();
    for k in ["service", "scope"] {
        if let Some(v) = param(c, k) {
            url += &format!("{}{k}={}", if url.contains('?') { '&' } else { '?' }, encoded(&v));
        }
    }
    let to = files::tmp("token");
    host::get(&url, &to, MAX_TOKEN, &[]).map_err(|e| format!("{url}: {e}"))?;
    let j = Json::parse(&files::text(&to)?).ok_or("the registry's token is not JSON")?;
    files::remove(&to);
    j.str("token").or(j.str("access_token")).map(String::from).ok_or_else(|| "the registry sent no token".into())
}

/// `s` as a query's value.
fn encoded(s: &str) -> String {
    let plain = |b: u8| b.is_ascii_alphanumeric() || b"-._~".contains(&b);
    s.bytes().map(|b| if plain(b) { (b as char).to_string() } else { format!("%{b:02X}") }).collect()
}

impl Client {
    pub fn new(r: Ref) -> Self {
        Client { r, token: None }
    }

    /// `/v2/name/<path>` into the file `to`, `max` bytes at most.
    pub fn get(&mut self, path: &str, to: &str, max: u64, accept: Option<&str>) -> Result<u64, String> {
        let url = format!("{}/{path}", self.r.base);
        let base = &self.r.base;
        let mut get = |token: Option<&str>| {
            let mut headers = Vec::new();
            if let Some(a) = accept {
                headers.push(format!("Accept: {a}"));
            }
            if let Some(t) = token {
                headers.push(format!("Authorization: Bearer {t}"));
            }
            host::get(&url, to, max, &headers)
        };
        authorized(&url, &mut self.token, &mut get, &mut |c| login(base, c))
    }

    fn manifest(&mut self, reference: &str) -> Result<Json, String> {
        let to = files::tmp("manifest");
        self.get(&format!("manifests/{reference}"), &to, MAX_JSON, Some(MANIFESTS))?;
        // A tag has no ':'.
        if reference.contains(':') && files::digest(&to)? != sha256(reference)? {
            return Err(format!("{reference}: the registry sent something else"));
        }
        let t = files::text(&to)?;
        files::remove(&to);
        Json::parse(&t).ok_or_else(|| "the manifest is not JSON".into())
    }

    /// The layers of the image for `platform`, bottom first.
    pub fn layers(&mut self, platform: &Platform) -> Result<Vec<Layer>, String> {
        let reference = self.r.reference.clone();
        let mut m = self.manifest(&reference)?;
        if m.get("manifests").is_some() {
            let fits = |p: &&Json| p.get("platform").is_some_and(|x| x.str("os") == Some("linux") && platform.fits(x));
            let p = m.list("manifests").iter().find(fits).ok_or_else(|| format!("no linux/{platform} image"))?;
            let d = sha256(p.str("digest").unwrap_or_default())?.to_string();
            m = self.manifest(&d)?;
        } else if let Some(c) = m.get("config").and_then(|c| c.str("digest")).map(String::from) {
            // Without an index, only its config says what an image is for.
            sha256(&c)?;
            let to = files::tmp("config");
            self.get(&format!("blobs/{c}"), &to, MAX_JSON, None)?;
            if files::digest(&to)? != c {
                return Err(format!("{c}: the registry sent something else"));
            }
            let config = Json::parse(&files::text(&to)?);
            files::remove(&to);
            if let Some(j) = config.filter(|j| j.str("architecture").is_some() && !platform.fits(j)) {
                let p = Platform { arch: j.str("architecture").unwrap_or_default(), variant: j.str("variant") };
                return Err(format!("an image for {p}, not {platform}"));
            }
        }
        let layers: Vec<Layer> = m
            .list("layers")
            .iter()
            .map(|l| Layer {
                digest: l.str("digest").unwrap_or_default().into(),
                size: l.num("size").unwrap_or(0.0) as u64,
                media: l.str("mediaType").unwrap_or_default().into(),
            })
            .collect();
        if layers.is_empty() {
            return Err("not an image manifest".into());
        }
        for l in &layers {
            sha256(&l.digest)?;
        }
        Ok(layers)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn refs() {
        let r = |s| parse(s).unwrap();
        assert_eq!(r("alpine").base, "https://registry-1.docker.io/v2/library/alpine");
        assert_eq!(r("alpine").reference, "latest");
        assert_eq!(r("quay.io/fedora/fedora-bootc:42").base, "https://quay.io/v2/fedora/fedora-bootc");
        assert_eq!(r("quay.io/fedora/fedora-bootc:42").reference, "42");
        let d = format!("sha256:{}", "0a".repeat(32));
        assert_eq!(parse(&format!("ghcr.io/a/b@{d}")).unwrap().reference, d);
        assert!(parse("ghcr.io/a/b@sha256:ab").is_err());
        assert!(parse(&format!("ghcr.io/a/b@sha512:{}", "0a".repeat(64))).is_err());
        assert!(sha256(&format!("sha256:{}/../x", "0a".repeat(30))).is_err());
        assert_eq!(r("http://10.0.2.2:5000/test").base, "http://10.0.2.2:5000/v2/test");
        assert_eq!(r("localhost/x:1").base, "https://localhost/v2/x");
        assert!(parse("ghcr.io/").is_err());
        let arm = Platform { arch: "arm64", variant: Some("v8") };
        let fits = |p: &Platform, j: &str| p.fits(&Json::parse(j).unwrap());
        assert!(fits(&arm, r#"{"architecture":"arm64","variant":"v8"}"#));
        assert!(fits(&arm, r#"{"architecture":"arm64"}"#));
        assert!(!fits(&arm, r#"{"architecture":"arm64","variant":"v7"}"#));
        assert!(!fits(&arm, r#"{"architecture":"arm","variant":"v8"}"#));
        assert!(fits(&Platform { arch: "amd64", variant: None }, r#"{"architecture":"amd64","variant":"v3"}"#));
        let c = r#"Bearer realm="https://ghcr.io/token",service="ghcr.io",scope="repository:a/b:pull""#;
        assert_eq!(param(c, "realm").unwrap(), "https://ghcr.io/token");
        assert_eq!(param(c, "scope").unwrap(), "repository:a/b:pull");
        assert_eq!(param(c, "service").unwrap(), "ghcr.io");
        let c = r#"bearer Realm="https://r/t?service=x", error_scope="no", scope=plain,service="a b&c=d""#;
        assert_eq!(param(c, "realm").unwrap(), "https://r/t?service=x");
        assert_eq!((param(c, "scope").unwrap(), param(c, "service").unwrap()), ("plain".into(), "a b&c=d".into()));
        assert_eq!(param(r#"Basic realm="r""#, "realm"), None);
        assert_eq!(encoded("repository:a/b:pull a&b=c"), "repository%3Aa%2Fb%3Apull%20a%26b%3Dc");
    }

    /// The registry takes only the token `valid`; each login hands out the next of `tokens`.
    fn pull(token: Option<&str>, valid: &str, tokens: &[&str]) -> (Result<u64, String>, usize) {
        let mut token = token.map(String::from);
        let (mut logins, mut tries) = (0, 0);
        let mut get = |t: Option<&str>| {
            tries += 1;
            if t == Some(valid) {
                return Ok(1);
            }
            Err(GetError::Status(Status { code: 401, authenticate: Some(r#"Bearer realm="https://t""#.into()) }))
        };
        let mut login = |_: &str| {
            logins += 1;
            Ok(tokens[logins - 1].to_string())
        };
        let r = authorized("u", &mut token, &mut get, &mut login);
        assert!(tries <= 2);
        (r, logins)
    }

    #[test]
    fn tokens_renewed() {
        assert_eq!(pull(None, "a", &["a"]), (Ok(1), 1));
        assert_eq!(pull(Some("a"), "a", &[]), (Ok(1), 0));
        // Run out during the pull.
        assert_eq!(pull(Some("old"), "new", &["new"]), (Ok(1), 1));
        // Turned away again: once is all.
        assert!(matches!(pull(Some("old"), "x", &["new", "newer"]), (Err(_), 1)));
    }
}
