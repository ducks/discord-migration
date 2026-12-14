use discord_migration::media::{public_ip, Downloader};
#[test]
fn rejects_private_loopback_and_mapped_addresses() {
    for address in [
        "127.0.0.1",
        "10.0.0.1",
        "172.16.0.1",
        "192.168.1.1",
        "169.254.169.254",
        "100.64.0.1",
        "0.0.0.0",
        "::1",
        "::ffff:127.0.0.1",
        "fe80::1",
        "fc00::1",
        "2001:db8::1",
    ] {
        assert!(!public_ip(address.parse().unwrap()), "{address}");
    }
    assert!(public_ip("1.1.1.1".parse().unwrap()));
    assert!(Downloader::new(100, 100, Some("http://example.com")).is_err());
}
