fn main() {
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows") {
        return;
    }
    println!("cargo:rerun-if-changed=packaging/clipneo.rc");
    println!("cargo:rerun-if-changed=packaging/clipneo.ico");
    let version = env!("CARGO_PKG_VERSION");
    let definitions = [
        format!("CLIPNEO_VERSION={},0", version.replace('.', ",")),
        format!("CLIPNEO_VERSION_TEXT={version}"),
    ];
    embed_resource::compile_for(
        "packaging/clipneo.rc",
        ["clipneo"],
        embed_resource::ParamsMacrosAndIncludeDirs(definitions, ["packaging"]),
    )
    .manifest_required()
    .expect("无法嵌入 ClipNeo 的 Windows 图标和版本信息");
}
