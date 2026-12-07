fn main() {
    let config = slint_build::CompilerConfiguration::new().with_style("fluent-dark".into());
    slint_build::compile_with_config("ui/app.slint", config).unwrap();

    // Windows 最终 exe 的图标、版本信息和管理员清单由发布脚本在构建后
    // 通过 go-winres patch 写入。不要在这里传递链接参数：当前 GNU 工具链
    // 会把链接参数同时作用于构建脚本自身，导致 release 构建脚本无法执行。
    println!("cargo:rerun-if-changed=ui/app.slint");
}
