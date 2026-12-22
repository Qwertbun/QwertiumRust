//! Override only project destinations. URLs and TLS names stay unchanged.
use std::sync::atomic::{AtomicBool, Ordering};
static ALTERNATIVE: AtomicBool = AtomicBool::new(false);
const RELAY: &str = "proxy.mine-souls.ru";
const HOSTS: [&str; 2] = ["owa.mine-souls.ru", "server.mine-souls.ru"];
pub fn set(enabled: bool) {
    ALTERNATIVE.store(enabled, Ordering::Release);
}
pub fn enabled() -> bool {
    ALTERNATIVE.load(Ordering::Acquire)
}
pub fn destination(host: &str) -> &str {
    if enabled() { routed_host(host) } else { host }
}
fn routed_host(host: &str) -> &str {
    if host == "95.139.83.21"
        || HOSTS
            .iter()
            .any(|name| host.trim_end_matches('.').eq_ignore_ascii_case(name))
    {
        RELAY
    } else {
        host
    }
}
struct RelayDns;
impl reqwest::dns::Resolve for RelayDns {
    fn resolve(&self, name: reqwest::dns::Name) -> reqwest::dns::Resolving {
        Box::pin(async move {
            let addresses = tokio::net::lookup_host((routed_host(name.as_str()), 0)).await?;
            Ok(Box::new(addresses.collect::<Vec<_>>().into_iter()) as reqwest::dns::Addrs)
        })
    }
}
macro_rules! routed_builder {
    ($name:ident, $builder:ty) => {
        pub fn $name(mut builder: $builder) -> $builder {
            if enabled() {
                builder = builder
                    .no_proxy()
                    .dns_resolver(std::sync::Arc::new(RelayDns));
            }
            builder
        }
    };
}
routed_builder!(http, reqwest::ClientBuilder);
routed_builder!(blocking, reqwest::blocking::ClientBuilder);
pub fn java_agent(root: &std::path::Path) -> anyhow::Result<tempfile::NamedTempFile> {
    use std::io::Write;
    let mut jar = tempfile::Builder::new()
        .prefix("msrp-route-")
        .suffix(".jar")
        .tempfile_in(root)?;
    jar.write_all(include_bytes!(concat!(env!("OUT_DIR"), "/route.jar")))?;
    jar.flush()?;
    Ok(jar)
}
pub fn agent_arg(path: &std::path::Path) -> String {
    format!(
        "-javaagent:{}={RELAY},{},95.139.83.21",
        path.display(),
        HOSTS.join(",")
    )
}

#[test]
fn relay_dns_is_scoped() {
    for host in ["OWA.mine-souls.ru.", HOSTS[1], "95.139.83.21"] {
        assert_eq!(routed_host(host), "proxy.mine-souls.ru");
    }
    assert_eq!(routed_host("example.org"), "example.org");
    assert!(agent_arg(std::path::Path::new("route.jar")).contains("=proxy.mine-souls.ru,"));
}
