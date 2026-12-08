fn is_loopback(url: &reqwest::Url) -> bool {
    let Some(host) = url.host_str() else {
        return false;
    };
    let host = host.trim_start_matches('[').trim_end_matches(']');
    let name = host.trim_end_matches('.');
    if name == "localhost" || name.ends_with(".localhost") {
        return true;
    }
    host.parse::<std::net::IpAddr>()
        .is_ok_and(|ip| ip.is_loopback())
}

pub fn client_for(
    url: &str,
    timeout: Option<std::time::Duration>,
) -> Result<reqwest::Client, reqwest::Error> {
    let direct = reqwest::Url::parse(url).is_ok_and(|url| is_loopback(&url));
    let mut builder = reqwest::Client::builder();
    if direct {
        builder = builder.no_proxy();
    }
    if let Some(timeout) = timeout {
        builder = builder.timeout(timeout);
    }
    builder.build()
}

#[cfg(test)]
mod tests {
    use super::is_loopback;

    #[test]
    fn loopback_hosts_are_recognised() {
        let loopback = |url: &str| is_loopback(&reqwest::Url::parse(url).unwrap());
        assert!(loopback("http://localhost:8080/x"));
        assert!(loopback("http://localhost./x"));
        assert!(loopback("http://app.localhost/x"));
        assert!(loopback("http://127.0.0.1/"));
        assert!(loopback("http://[::1]:9000/"));
        assert!(!loopback("http://example.com/"));
        assert!(!loopback("http://notlocalhost/"));
        assert!(!loopback("http://10.0.0.1/"));
    }
}
