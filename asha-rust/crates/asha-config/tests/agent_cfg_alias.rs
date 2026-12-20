// Does the TREE-spelled config value reach the FLAT key the agent
// reads? The user's config spells the agent keys in the
// BLUETOOTH.PAIRING.AGENT.* tree (as config.example.json documents);
// the coordinator reads DBUS.AGENT_AUTO_AUTHORIZE — the registry maps
// both spellings onto one canonical key, and this test pins that the
// mapping actually resolves a file value through both spellings.
use asha_config::loader::ConfigLoader;
use asha_config::{ConfigResolver, TypeHint};
use serde_json::json;

#[test]
fn tree_spelled_agent_keys_reach_the_flat_agent_keys() {
    // The tree layout from config.example.json.
    let map = json!({
        "BLUETOOTH": {"PAIRING": {"AGENT": {
            "AGENT_AUTO_AUTHORIZE": true,
            "AGENT": true,
            "AGENT_CAPABILITY": "NoInputNoOutput"
        }}}
    })
    .as_object()
    .unwrap()
    .clone();
    let loader = ConfigLoader::new(None, None, Some(map), None).unwrap();
    let resolver = ConfigResolver::new(loader);
    assert_eq!(
        resolver
            .get(
                "DBUS.AGENT_AUTO_AUTHORIZE",
                TypeHint::Bool,
                None,
                None,
                None
            )
            .as_bool(),
        Some(true),
        "the tree spelling BLUETOOTH.PAIRING.AGENT.AGENT_AUTO_AUTHORIZE \
         must reach the flat DBUS.AGENT_AUTO_AUTHORIZE read"
    );
    assert_eq!(
        resolver
            .get("DBUS.AGENT", TypeHint::Bool, None, None, None)
            .as_bool(),
        Some(true),
        "the tree spelling BLUETOOTH.PAIRING.AGENT.AGENT must reach \
         the flat DBUS.AGENT key"
    );
    assert_eq!(
        resolver
            .get("DBUS.AGENT_CAPABILITY", TypeHint::Str, None, None, None)
            .as_str(),
        Some("NoInputNoOutput"),
        "the tree spelling must reach the capability key too"
    );
}
