//! Override only project destinations. URLs and TLS names stay unchanged.
use std::sync::atomic::{AtomicBool, Ordering};
static ALTERNATIVE: AtomicBool = AtomicBool::new(false);
const RELAY: &str = "31.77.70.191";
const HOSTS: [&str; 2] = ["owa.mine-souls.ru", "server.mine-souls.ru"];
pub fn set(enabled: bool) {
    ALTERNATIVE.store(enabled, Ordering::Release);
}
pub fn enabled() -> bool {
    ALTERNATIVE.load(Ordering::Acquire)
}
pub fn destination(host: &str) -> &str {
    if enabled()
        && (host == "95.139.83.21"
            || HOSTS
                .iter()
                .any(|name| host.trim_end_matches('.').eq_ignore_ascii_case(name)))
    {
        RELAY
    } else {
        host
    }
}
macro_rules! routed_builder {
    ($name:ident, $builder:ty) => {
        pub fn $name(mut builder: $builder) -> $builder {
            if enabled() {
                builder = builder.no_proxy();
                for host in HOSTS {
                    builder = builder
                        .resolve(host, (RELAY.parse::<std::net::IpAddr>().unwrap(), 0).into());
                }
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
