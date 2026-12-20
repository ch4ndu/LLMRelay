fn main() {
    println!("cargo:rerun-if-changed=resources/trip-explorer/0.15.3");
    println!("cargo:rerun-if-changed=resources/workflows/trip-explorer-0.15.3-agentpane-1.json");
    println!("cargo:rerun-if-changed=resources/prompts/trip-overlay.md");
}
