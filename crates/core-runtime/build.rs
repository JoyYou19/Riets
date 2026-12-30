fn main() -> std::io::Result<()> {
    println!("cargo:rerun-if-changed=../../web-ui/dist");
    std::fs::create_dir_all("../../web-ui/dist")
}
