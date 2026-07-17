fn main() {
    // Windows のみ: exe にアイコンリソースを埋め込む
    #[cfg(windows)]
    {
        winresource::WindowsResource::new()
            .set_icon("assets/app_icon.ico")
            .compile()
            .expect("アイコンリソースの埋め込みに失敗");
    }
}
