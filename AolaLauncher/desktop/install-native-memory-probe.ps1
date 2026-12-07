Add-Integration 'desktop/Cargo.toml' "`n[features]`n" "`n[features]`naola-native-memory-probe = []`n"
$windowsDependencies = "[target.'cfg(windows)'.dependencies]"
Add-Integration 'desktop/Cargo.toml' $windowsDependencies ($windowsDependencies + "`n" + 'mimalloc = { version = "=0.1.52", default-features = false }')
Add-Integration 'desktop/src/main.rs' 'mod packet_lab;' ("mod packet_lab;`n" + '#[cfg(all(feature = "aola-native-memory-probe", not(feature = "tracy")))]' + "`nmod aola_native_memory;")
Copy-Item -LiteralPath "$PSScriptRoot/aola_native_memory.rs" -Destination "$upstream/desktop/src/aola_native_memory.rs"
$idle = '    fn about_to_wait(&mut self, event_loop: &ActiveEventLoop) {'
$sample = @'
        #[cfg(all(feature = "aola-native-memory-probe", not(feature = "tracy")))]
        crate::aola_native_memory::sample();
'@
Add-Integration 'desktop/src/app.rs' $idle ($idle + "`n" + $sample.Replace("`r`n", "`n"))
$allocator = @'
#[cfg(all(windows, not(feature = "tracy"), not(feature = "aola-native-memory-probe")))]
#[global_allocator]
static GLOBAL: mimalloc::MiMalloc = mimalloc::MiMalloc;

'@
$version = 'static RUFFLE_VERSION: &str = concat!('
Add-Integration 'desktop/src/main.rs' $version ($allocator.Replace("`r`n", "`n") + "`n" + $version)
