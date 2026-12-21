//! 把 assets/app.rc（exe 图标）编进二进制。
//!
//! 需要 Windows SDK 的 rc.exe；找不到时只打印警告，不阻断构建。

fn main() {
    println!("cargo:rerun-if-changed=assets/app.rc");
    println!("cargo:rerun-if-changed=assets/icon.ico");

    if let Err(e) = embed_resource::compile("assets/app.rc", embed_resource::NONE).manifest_optional()
    {
        println!("cargo:warning=嵌入 exe 图标失败（{e}），程序仍可正常构建运行");
    }
}
