use discord_migration::{export::permissions, store::Store};
use serde_json::json;
#[test]
fn page_and_checkpoint_transaction_rolls_back_together() {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(dir.path()).unwrap();
    store.job("channel/1").unwrap();
    let result: anyhow::Result<()> = store.transaction(|| {
        store.put("message", "1", &json!({"content":"test"}))?;
        store.progress("channel/1", Some("1"), true)?;
        anyhow::bail!("interrupted before commit")
    });
    assert!(result.is_err());
    drop(store);
    let store = Store::open(dir.path()).unwrap();
    assert!(store
        .get::<serde_json::Value>("message", "1")
        .unwrap()
        .is_none());
    assert_eq!(store.job("channel/1").unwrap(), (None, false));
}
#[test]
fn permission_overwrites_follow_discord_precedence() {
    let roles = json!([{"id":"1","permissions":"66560"},{"id":"2","permissions":"0"}]);
    let member = json!({"roles":["2"]});
    let channel = json!({"permission_overwrites":[{"id":"1","type":0,"allow":"0","deny":"65536"},{"id":"2","type":0,"allow":"65536","deny":"0"},{"id":"99","type":1,"allow":"0","deny":"1024"}]});
    assert_eq!(
        permissions("1", "99", &roles, &member, &channel).unwrap(),
        65536
    );
    let roles = json!([{"id":"1","permissions":"8"}]);
    assert_eq!(
        permissions("1", "99", &roles, &member, &channel).unwrap(),
        u64::MAX
    );
}
#[test]
fn mock_cannot_forward_tokens_to_external_hosts() {
    assert!(discord_migration::discord::Discord::mock("https://example.com/api/v10").is_err());
    assert!(discord_migration::discord::Discord::mock("http://127.0.0.1:1234/api/v10").is_ok());
}
