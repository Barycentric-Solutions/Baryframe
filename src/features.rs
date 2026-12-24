//! features.py: build-time choices. An optional Python module counts as present in this build only once it is ported,
//! so the Rust app behaves like the installed app with the unported optional modules left out, which the Python code supports.
pub const PORTED: &[&str] = &["deskui","controls","native","codex_cli","claude_cli","schedule","alternate","evidence","provider_store","lifecycle","egress","gitrelay","remote","helper","mcplink","github_flow","postbox","xmail","workers","cli"];
pub fn present(name: &str) -> bool {
    if (name == "claude_cli" || name == "codex_cli") && !present("native") { return false }
    if name == "github_flow" && !present("gitrelay") { return false }
    PORTED.contains(&name)
}
