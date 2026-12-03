//! 链接配置：定位 libmpv（libs/mpv 目录）

fn main() {
    let manifest = std::env::var("CARGO_MANIFEST_DIR").unwrap();
    let lib_dir = format!("{}/libs/mpv", manifest);

    // 头文件位置（libmpv2-sys 默认 include/ 相对路径通过 MPV_SOURCE 或手动指定）
    println!("cargo:rustc-link-search=native={}", lib_dir);
    println!("cargo:rustc-link-lib=dylib=mpv");
    println!("cargo:include={}/include", lib_dir);

    // 源文件变化时重新构建
    println!("cargo:rerun-if-changed=libs/mpv/libmpv.dll.a");
}
