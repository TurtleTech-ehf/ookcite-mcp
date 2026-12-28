//! Generate Rust bindings from the public Cap'n Proto compiler request.
//! Installing the command line client requires only the Rust toolchain.

fn main() {
    println!("cargo:rerun-if-changed=contract/citation.bin");
    capnpc::codegen::CodeGenerationCommand::new()
        .output_directory(std::env::var_os("OUT_DIR").expect("build directory"))
        .run(&include_bytes!("contract/citation.bin")[..])
        .expect("generate the citation interface");
}
