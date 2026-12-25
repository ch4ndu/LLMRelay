fn main() {
    println!("cargo:rerun-if-changed=resources/trip-explorer/0.19.0");
    println!("cargo:rerun-if-changed=resources/workflows/trip-explorer-0.19.0-agentpane-1.json");
    println!("cargo:rerun-if-changed=resources/prompts/trip-overlay.md");
}
