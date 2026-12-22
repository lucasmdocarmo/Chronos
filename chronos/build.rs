fn main() {
    // The dashboard is built into the program, so a change to it needs a new build.
    println!("cargo::rerun-if-changed=ui");
}
