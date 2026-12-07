use crate::sandbox::SandboxType;

use gc_arena::{Collect, Finalization, Gc, GcWeak, Mutation};
use std::collections::HashMap;
use std::fmt::{Debug, Formatter};
use std::hash::{Hash, Hasher};
use std::ops::Deref;
use std::sync::{Arc, Mutex, OnceLock, Weak};
use swf::{Fixed8, HeaderExt, Rectangle, Twips};
use url::Url;

pub type SwfStream<'a> = swf::read::Reader<'a>;

/// A shared pointer to a `SwfMovieData`.
#[derive(Clone, Collect, Copy, Debug)]
#[collect(no_drop)]
pub struct SwfMovie<'gc>(Gc<'gc, SwfMovieData>);

impl<'gc> SwfMovie<'gc> {
    pub fn new(mc: &Mutation<'gc>, data: SwfMovieData) -> Self {
        SwfMovie(Gc::new(mc, data))
    }

    pub fn downgrade(self) -> SwfMovieWeak<'gc> {
        SwfMovieWeak(Gc::downgrade(self.0))
    }

    pub fn as_ptr(self) -> *const SwfMovieData {
        Gc::as_ptr(self.0)
    }

    pub fn ptr_eq(this: &Self, other: &Self) -> bool {
        std::ptr::eq(this.as_ptr(), other.as_ptr())
    }
}

impl Deref for SwfMovie<'_> {
    type Target = SwfMovieData;

    fn deref(&self) -> &Self::Target {
        &self.0
    }
}

impl PartialEq for SwfMovie<'_> {
    fn eq(&self, other: &Self) -> bool {
        Gc::ptr_eq(self.0, other.0)
    }
}

impl Eq for SwfMovie<'_> {}

impl Hash for SwfMovie<'_> {
    fn hash<H: Hasher>(&self, state: &mut H) {
        Gc::as_ptr(self.0).hash(state);
    }
}

/// Like `SwfMovie`, but is a weak reference.
#[derive(Clone, Collect, Copy, Debug)]
#[collect(no_drop)]
pub struct SwfMovieWeak<'gc>(GcWeak<'gc, SwfMovieData>);

impl<'gc> SwfMovieWeak<'gc> {
    pub fn upgrade(&self, mc: &Mutation<'gc>) -> Option<SwfMovie<'gc>> {
        self.0.upgrade(mc).map(SwfMovie)
    }

    pub fn is_dead(&self, fc: &Finalization<'gc>) -> bool {
        self.0.is_dead(fc)
    }

    pub fn resurrect(&self, fc: &Finalization<'gc>) -> Option<SwfMovie<'gc>> {
        self.0.resurrect(fc).map(SwfMovie)
    }
}

#[derive(Copy, Clone, Eq, PartialEq, Hash)]
struct SwfDecompressKey {
    compressed_len: usize,
    fnv1a: u64,
    fnv1a_rev: u64,
    head: u64,
    tail: u64,
}

impl SwfDecompressKey {
    fn from_bytes(data: &[u8]) -> Self {
        let mut h1: u64 = 0xcbf29ce484222325;
        for &b in data {
            h1 ^= b as u64;
            h1 = h1.wrapping_mul(0x100000001b3);
        }
        let mut h2: u64 = 0x84222325cbf29ce4;
        for &b in data.iter().rev() {
            h2 ^= b as u64;
            h2 = h2.wrapping_mul(0x100000001b3);
        }
        let mut head = 0u64;
        for &b in data.iter().take(8) {
            head = (head << 8) | u64::from(b);
        }
        let mut tail = 0u64;
        for &b in data.iter().rev().take(8) {
            tail = (tail << 8) | u64::from(b);
        }
        Self {
            compressed_len: data.len(),
            fnv1a: h1,
            fnv1a_rev: h2,
            head,
            tail,
        }
    }
}

struct CachedDecompressedSwf {
    header: HeaderExt,
    data: Weak<SwfBufAndVersion>,
}

fn decompressed_swf_cache() -> &'static Mutex<HashMap<SwfDecompressKey, CachedDecompressedSwf>> {
    static CACHE: OnceLock<Mutex<HashMap<SwfDecompressKey, CachedDecompressedSwf>>> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(HashMap::new()))
}

// Bundles the data buffer with its SWF version, so `SwfSlice::read_from` can construct
// a reader (which needs to specify the SWF version) without having access to the full
// `SwfMovieData`.
type SwfBufAndVersion = (SwfBytes, u8);

/// Minimum uncompressed SWF size (bytes) to spill into a read-only, delete-on-close
/// memory-mapped file on Windows so cold SWFs do not occupy Private Bytes.
#[cfg(windows)]
const MMAP_SWF_MIN_BYTES: usize = 32 * 1024;

#[cfg(windows)]
pub mod win_mmap {
    use std::ffi::c_void;
    use std::fs::{File, OpenOptions};
    use std::io::Write;
    use std::os::windows::fs::OpenOptionsExt;
    use std::os::windows::io::AsRawHandle;
    use std::ptr;
    use std::sync::atomic::{AtomicU64, Ordering};

    const FILE_ATTRIBUTE_TEMPORARY: u32 = 0x0000_0100;
    const FILE_FLAG_DELETE_ON_CLOSE: u32 = 0x0400_0000;
    const PAGE_READONLY: u32 = 0x02;
    const FILE_MAP_READ: u32 = 0x0004;

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn CreateFileMappingW(
            h_file: *mut c_void,
            lp_file_mapping_attributes: *const c_void,
            fl_protect: u32,
            dw_maximum_size_high: u32,
            dw_maximum_size_low: u32,
            lp_name: *const u16,
        ) -> *mut c_void;
        fn MapViewOfFile(
            h_file_mapping_object: *mut c_void,
            dw_desired_access: u32,
            dw_file_offset_high: u32,
            dw_file_offset_low: u32,
            dw_number_of_bytes_to_map: usize,
        ) -> *mut c_void;
        fn UnmapViewOfFile(lp_base_address: *const c_void) -> i32;
        fn CloseHandle(h_object: *mut c_void) -> i32;
    }

    pub struct MmapSwfBuf {
        ptr: *const u8,
        len: usize,
        mapping: *mut c_void,
        _file: File,
    }

    // SAFETY: The mapped view is read-only (`PAGE_READONLY` / `FILE_MAP_READ`)
    // and lives until `Drop` unmaps it and closes the handle.
    unsafe impl Send for MmapSwfBuf {}
    unsafe impl Sync for MmapSwfBuf {}

    impl MmapSwfBuf {
        pub fn try_from_slice(bytes: &[u8]) -> Option<Self> {
            if bytes.is_empty() {
                return None;
            }
            static SEQ: AtomicU64 = AtomicU64::new(0);
            let dir = std::env::temp_dir().join("aola-swf-mmap");
            let _ = std::fs::create_dir_all(&dir);
            let id = SEQ.fetch_add(1, Ordering::Relaxed);
            let path = dir.join(format!("swf-{}-{id}.bin", std::process::id()));
            let mut file = OpenOptions::new()
                .read(true)
                .write(true)
                .create(true)
                .truncate(true)
                .custom_flags(FILE_ATTRIBUTE_TEMPORARY | FILE_FLAG_DELETE_ON_CLOSE)
                .open(&path)
                .ok()?;
            file.write_all(bytes).ok()?;

            let handle = file.as_raw_handle();
            let mapping = unsafe {
                CreateFileMappingW(
                    handle,
                    ptr::null(),
                    PAGE_READONLY,
                    0,
                    0,
                    ptr::null(),
                )
            };
            if mapping.is_null() {
                return None;
            }
            let view = unsafe { MapViewOfFile(mapping, FILE_MAP_READ, 0, 0, bytes.len()) };
            if view.is_null() {
                unsafe {
                    CloseHandle(mapping);
                }
                return None;
            }
            Some(Self {
                ptr: view as *const u8,
                len: bytes.len(),
                mapping,
                _file: file,
            })
        }

        #[inline]
        pub fn as_slice(&self) -> &[u8] {
            // SAFETY: `ptr` is a valid read-only mapping of `len` bytes for the lifetime of `self`.
            unsafe { std::slice::from_raw_parts(self.ptr, self.len) }
        }
    }

    impl Drop for MmapSwfBuf {
        fn drop(&mut self) {
            unsafe {
                UnmapViewOfFile(self.ptr as *const c_void);
                CloseHandle(self.mapping);
            }
        }
    }
}

#[derive(Collect)]
#[collect(require_static)]
enum SwfBytes {
    Heap(Vec<u8>),
    #[cfg(windows)]
    Mapped(win_mmap::MmapSwfBuf),
}

impl Debug for SwfBytes {
    fn fmt(&self, f: &mut Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Heap(v) => f.debug_tuple("Heap").field(&v.len()).finish(),
            #[cfg(windows)]
            Self::Mapped(m) => f.debug_tuple("Mapped").field(&m.as_slice().len()).finish(),
        }
    }
}

impl SwfBytes {
    fn empty() -> Self {
        Self::Heap(Vec::new())
    }

    fn from_vec(data: Vec<u8>) -> Self {
        #[cfg(windows)]
        {
            if data.len() >= MMAP_SWF_MIN_BYTES
                && let Some(mapped) = win_mmap::MmapSwfBuf::try_from_slice(&data)
            {
                return Self::Mapped(mapped);
            }
        }
        Self::Heap(data)
    }
}

impl Deref for SwfBytes {
    type Target = [u8];

    #[inline]
    fn deref(&self) -> &[u8] {
        match self {
            Self::Heap(v) => v.as_slice(),
            #[cfg(windows)]
            Self::Mapped(m) => m.as_slice(),
        }
    }
}

/// An open, fully parsed SWF movie ready to play back, either in a Player or a
/// MovieClip.
#[derive(Clone, Collect)]
#[collect(require_static)]
pub struct SwfMovieData {
    /// The SWF header parsed from the data stream.
    header: HeaderExt,

    /// Uncompressed SWF data (and version).
    data: Arc<SwfBufAndVersion>,

    /// The URL the SWF was downloaded from.
    url: String,

    /// The URL that triggered the SWF load.
    loader_url: Option<String>,

    /// Any parameters provided when loading this movie (also known as 'flashvars'),
    /// as a list of key-value pairs.
    parameters: Vec<(String, String)>,

    /// The suggest encoding for this SWF.
    encoding: &'static swf::Encoding,

    /// The compressed length of the entire datastream
    compressed_len: usize,

    /// Whether this SwfMovieData actually represents a loaded movie or fills in for
    /// something else, like an loaded image, filler movie, or error state.
    is_movie: bool,

    /// Whether this movie should be interpreted as AVM1, regardless of what the
    /// header declares.
    force_avm1: bool,

    /// Whether this movie was loaded using `Loader.loadBytes`.
    ///
    /// If this is `true`, the `url` field is likely meaningless, as the movie
    /// was loaded from bytes, not a URL. If this is `true`, an HTTP status
    /// event will not be fired on the `loaderInfo` of this movie.
    is_from_bytes: bool,

    /// Security sandbox type enforced for this movie.
    ///
    /// It absolutely cannot be changed after constructing
    /// the object in order to ensure proper sandboxing.
    sandbox_type: SandboxType,
}

impl SwfMovieData {
    /// Construct an empty movie.
    pub fn empty(swf_version: u8, loader_url: Option<String>) -> Self {
        let url = "file:///".to_string();
        let header = HeaderExt::default_with_swf_version(swf_version);

        // TODO What sandbox type should we use here?
        let sandbox_type = SandboxType::infer(url.as_str(), &header);
        Self {
            data: Arc::new((SwfBytes::empty(), header.version())),
            header,
            url,
            loader_url,
            parameters: Vec::new(),
            encoding: swf::UTF_8,
            compressed_len: 0,
            is_movie: false,
            force_avm1: false,
            is_from_bytes: false,
            sandbox_type,
        }
    }

    /// Construct an empty movie with a fake `compressed_len`.
    /// This is used by `Loader` when firing an initial `progress` event:
    /// `LoaderInfo.bytesTotal` is set to the actual value, but no data is available,
    /// and `LoaderInfo.parameters` is empty.
    pub fn fake_with_compressed_len(
        swf_version: u8,
        loader_url: Option<String>,
        compressed_len: usize,
    ) -> Self {
        let url = "file:///".to_string();
        let header = HeaderExt::default_with_swf_version(swf_version);

        // TODO What sandbox type should we use here?
        let sandbox_type = SandboxType::infer(url.as_str(), &header);
        Self {
            data: Arc::new((SwfBytes::empty(), header.version())),
            header,
            compressed_len,
            url,
            loader_url,
            parameters: Vec::new(),
            encoding: swf::UTF_8,
            is_movie: false,
            force_avm1: false,
            is_from_bytes: false,
            sandbox_type,
        }
    }

    /// Like `fake_with_compressed_len`, but uses actual data.
    /// This is used when loading a Bitmap to expose the underlying content
    pub fn fake_with_compressed_data(
        swf_version: u8,
        loader_url: Option<String>,
        compressed_data: Vec<u8>,
    ) -> Self {
        let url = "file:///".to_string();
        let header = HeaderExt::default_with_swf_version(swf_version);
        let compressed_len = compressed_data.len();

        // TODO What sandbox type should we use here?
        let sandbox_type = SandboxType::infer(url.as_str(), &header);
        Self {
            data: Arc::new((SwfBytes::from_vec(compressed_data), header.version())),
            header,
            url,
            loader_url,
            parameters: Vec::new(),
            encoding: swf::UTF_8,
            compressed_len,
            is_movie: false,
            force_avm1: false,
            is_from_bytes: false,
            sandbox_type,
        }
    }

    /// Constructs the error state movie stub in which some attributes have certain
    /// error values to signal that no valid file could be loaded.
    ///
    /// This happens if no file could be loaded or if the loaded content is no valid
    /// supported content.
    pub fn error_movie(movie_url: String) -> Self {
        let header = HeaderExt::default_error_header();

        // TODO What sandbox type should we use here?
        let sandbox_type = SandboxType::infer(movie_url.as_str(), &header);
        Self {
            data: Arc::new((SwfBytes::empty(), header.version())),
            header,
            url: movie_url,
            loader_url: None,
            parameters: Vec::new(),
            encoding: swf::UTF_8,
            compressed_len: 0,
            is_movie: false,
            force_avm1: false,
            is_from_bytes: false,
            sandbox_type,
        }
    }

    /// Construct a movie based on the contents of the SWF datastream. If the
    /// SWF was loaded specifically from the AVM2 method `Loader.loadBytes`,
    /// this method accepts extra information as a `LoadBytesInfo`.
    pub fn from_data(
        swf_data: &[u8],
        url: String,
        loader_url: Option<String>,
        load_bytes_info: Option<LoadBytesInfo>,
    ) -> Result<Self, swf::error::Error> {
        let compressed_len = swf_data.len();
        let cache_key = SwfDecompressKey::from_bytes(swf_data);
        let cached = {
            let guard = decompressed_swf_cache().lock().unwrap_or_else(|e| e.into_inner());
            guard.get(&cache_key).and_then(|entry| {
                entry
                    .data
                    .upgrade()
                    .map(|data| (entry.header.clone(), data))
            })
        };
        let (header, data) = if let Some((header, data)) = cached {
            (header, data)
        } else {
            let swf_buf = swf::read::decompress_swf(swf_data)?;
            let header = swf_buf.header;
            let arc = Arc::new((SwfBytes::from_vec(swf_buf.data), header.version()));
            let mut guard = decompressed_swf_cache().lock().unwrap_or_else(|e| e.into_inner());
            if guard.len() >= 128 {
                guard.retain(|_, v| v.data.strong_count() > 0);
            }
            guard.insert(
                cache_key,
                CachedDecompressedSwf {
                    header: header.clone(),
                    data: Arc::downgrade(&arc),
                },
            );
            (header, arc)
        };
        let encoding = swf::SwfStr::encoding_for_version(header.version());

        // The loader SWF has full control over the tags of a SWF loaded using
        // `Loader.loadBytes`, so if we were to use the sandbox type declared in
        // that SWF's header, the SWF could break sandboxing. Instead, always
        // use the sandbox type of the loader SWF, to ensure that it can't load
        // a child SWF with different sandboxing.
        let sandbox_type = load_bytes_info
            .map(|i| i.loader_sandbox_type)
            .unwrap_or_else(|| SandboxType::infer(url.as_str(), &header));

        let mut movie = Self {
            data,
            header,
            url,
            loader_url,
            parameters: Vec::new(),
            encoding,
            compressed_len,
            is_movie: true,
            force_avm1: false,
            is_from_bytes: load_bytes_info.is_some(),
            sandbox_type,
        };
        movie.append_parameters_from_url();
        Ok(movie)
    }

    /// Construct a movie based on a loaded image (JPEG, GIF or PNG).
    pub fn from_loaded_image(
        url: String,
        is_from_bytes: bool,
        length: usize,
        width: u32,
        height: u32,
    ) -> Self {
        let stage_size = Rectangle::ZERO
            .with_width(Twips::from_pixels_i32(width as i32))
            .with_height(Twips::from_pixels_i32(height as i32));
        let header = HeaderExt::default_with_uncompressed_len(length as i32, stage_size);
        let sandbox_type = SandboxType::infer(url.as_str(), &header);
        let mut movie = Self {
            data: Arc::new((SwfBytes::empty(), header.version())),
            header,
            url,
            loader_url: None,
            parameters: Vec::new(),
            encoding: swf::UTF_8,
            compressed_len: length,
            is_movie: false,
            force_avm1: false,
            is_from_bytes,
            sandbox_type,
        };
        movie.append_parameters_from_url();
        movie
    }

    fn append_parameters_from_url(&mut self) {
        match Url::parse(&self.url) {
            Ok(url) => {
                for (key, value) in url.query_pairs() {
                    self.parameters.push((key.into_owned(), value.into_owned()));
                }
            }
            Err(e) => {
                tracing::error!(
                    "Failed to parse loader URL when extracting query parameters: {}",
                    e
                );
            }
        }
    }

    pub fn header(&self) -> &HeaderExt {
        &self.header
    }

    /// Get the version of the SWF.
    pub fn version(&self) -> u8 {
        self.header.version()
    }

    pub fn data(&self) -> &[u8] {
        &self.data.0
    }

    /// Returns the suggested string encoding for the given SWF version.
    /// For SWF version 6 and higher, this is always UTF-8.
    /// For SWF version 5 and lower, this is locale-dependent,
    /// and we default to WINDOWS-1252.
    pub fn encoding(&self) -> &'static swf::Encoding {
        self.encoding
    }

    /// The width of the movie in twips.
    pub fn width(&self) -> Twips {
        self.header.stage_size().width()
    }

    /// The height of the movie in twips.
    pub fn height(&self) -> Twips {
        self.header.stage_size().height()
    }

    /// Get the URL this SWF was fetched from.
    pub fn url(&self) -> &str {
        &self.url
    }

    pub fn set_url(&mut self, url: String) {
        self.url = url;
    }

    pub fn set_force_avm1(&mut self) {
        self.force_avm1 = true;
    }

    pub fn is_from_bytes(&self) -> bool {
        self.is_from_bytes
    }

    /// Get the URL that triggered the fetch of this SWF.
    pub fn loader_url(&self) -> Option<&str> {
        self.loader_url.as_deref()
    }

    pub fn parameters(&self) -> &[(String, String)] {
        &self.parameters
    }

    pub fn append_parameters(&mut self, params: impl IntoIterator<Item = (String, String)>) {
        self.parameters.extend(params);
    }

    pub fn compressed_len(&self) -> usize {
        self.compressed_len
    }

    pub fn uncompressed_len(&self) -> i32 {
        self.header.uncompressed_len()
    }

    /// Whether the SWF's FileAttributes tag declares the SWF to be AVM2.
    pub fn is_declared_action_script_3(&self) -> bool {
        self.header.is_action_script_3()
    }

    /// Whether this `SwfMovieData` should be interpreted as AVM2.
    ///
    /// This usually is the same as `is_declared_action_script_3`, but will
    /// return false if this is an AVM2 movie loaded by AVM1 (which we mark by
    /// setting `force_avm1` to true).
    pub fn is_action_script_3(&self) -> bool {
        self.header.is_action_script_3() && !self.force_avm1
    }

    pub fn stage_size(&self) -> &Rectangle<Twips> {
        self.header.stage_size()
    }

    pub fn num_frames(&self) -> u16 {
        self.header.num_frames()
    }

    pub fn frame_rate(&self) -> Fixed8 {
        self.header.frame_rate()
    }

    pub fn is_movie(&self) -> bool {
        self.is_movie
    }

    pub fn sandbox_type(&self) -> SandboxType {
        self.sandbox_type
    }
}

impl Debug for SwfMovieData {
    fn fmt(&self, f: &mut Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SwfMovieData")
            .field("header", &self.header)
            .field("data", &self.data.0.len())
            .field("url", &self.url)
            .field("loader_url", &self.loader_url)
            .field("parameters", &self.parameters)
            .field("encoding", &self.encoding)
            .field("compressed_len", &self.compressed_len)
            .field("is_movie", &self.is_movie)
            .field("sandbox_type", &self.sandbox_type)
            .finish()
    }
}

/// A shared-ownership reference to some portion of an SWF datastream.
#[derive(Debug, Clone, Collect)]
#[collect(no_drop)]
pub struct SwfSlice {
    entire_data: Arc<SwfBufAndVersion>,
    pub start: usize,
    pub end: usize,
}

impl<'gc> From<SwfMovie<'gc>> for SwfSlice {
    fn from(movie: SwfMovie<'gc>) -> Self {
        let end = movie.data().len();

        Self {
            entire_data: movie.data.clone(),
            start: 0,
            end,
        }
    }
}

impl AsRef<[u8]> for SwfSlice {
    #[inline]
    fn as_ref(&self) -> &[u8] {
        self.data()
    }
}

impl SwfSlice {
    /// Creates an empty SwfSlice.
    #[inline]
    pub fn empty(movie: SwfMovie<'_>) -> Self {
        Self {
            entire_data: movie.data.clone(),
            start: 0,
            end: 0,
        }
    }

    /// Creates an empty SwfSlice of the same movie.
    #[inline]
    pub fn copy_empty(&self) -> Self {
        Self {
            entire_data: self.entire_data.clone(),
            start: 0,
            end: 0,
        }
    }

    /// Construct a new SwfSlice from a regular slice.
    ///
    /// This function panics if the given slice is not a subslice of the current
    /// slice.
    pub fn to_subslice(&self, slice: &[u8]) -> Self {
        let self_pval = self.entire_data.0.as_ptr() as usize;
        let slice_pval = slice.as_ptr() as usize;

        if (self_pval + self.start) <= slice_pval && slice_pval < (self_pval + self.end) {
            Self {
                entire_data: self.entire_data.clone(),
                start: slice_pval - self_pval,
                end: (slice_pval - self_pval) + slice.len(),
            }
        } else {
            self.copy_empty()
        }
    }

    /// Construct a new SwfSlice from a movie subslice.
    ///
    /// This function allows subslices outside the current slice to be formed,
    /// as long as they are valid subslices of the movie itself.
    pub fn to_unbounded_subslice(&self, slice: &[u8]) -> Self {
        let self_pval = self.entire_data.0.as_ptr() as usize;
        let self_len = self.entire_data.0.len();
        let slice_pval = slice.as_ptr() as usize;

        if self_pval <= slice_pval && slice_pval < (self_pval + self_len) {
            Self {
                entire_data: self.entire_data.clone(),
                start: slice_pval - self_pval,
                end: (slice_pval - self_pval) + slice.len(),
            }
        } else {
            self.copy_empty()
        }
    }

    /// Construct a new SwfSlice from a SwfStream.
    ///
    /// This is intended to allow constructing references to the contents of a
    /// given SWF tag.
    ///
    /// If the reader references a slice outside the bounds of the current
    /// slice, or the given reader refers to a different underlying movie, this
    /// function returns an empty slice.
    pub fn resize_to_reader(&self, reader: &SwfStream<'_>) -> Self {
        self.to_subslice(reader.get_ref())
    }

    /// Convert the SwfSlice into a standard data slice.
    pub fn data(&self) -> &[u8] {
        &self.entire_data.0[self.start..self.end]
    }

    /// Access the entire data of the movie backing this SwfSlice.
    pub fn entire_data(&self) -> &[u8] {
        &self.entire_data.0
    }

    /// Checks if this slice is empty
    pub fn is_empty(&self) -> bool {
        self.end == self.start
    }

    /// Construct a reader for this slice.
    ///
    /// The `from` parameter is the offset to start reading the slice from.
    pub fn read_from(&self, from: u64) -> swf::read::Reader<'_> {
        let swf_version = self.entire_data.1;
        swf::read::Reader::new(&self.data()[from as usize..], swf_version)
    }

    /// Get the length of the SwfSlice.
    pub fn len(&self) -> usize {
        self.end - self.start
    }
}

/// Extra information provided when a SWF is loaded using `Loader.loadBytes`
/// (as opposed to when it is loaded from a URL).
#[derive(Clone, Copy)]
pub struct LoadBytesInfo {
    pub loader_sandbox_type: SandboxType,
}

#[cfg(test)]
mod tests {
    use super::*;

    fn minimal_uncompressed_swf() -> Vec<u8> {
        // Minimal valid SWF10 uncompressed movie: FWS, version 10, rect 1 byte (0x00), fps 24 (0x1800),
        // 1 frame (0x0001), ShowFrame (0x40 0x00), End (0x00 0x00) => 21 bytes total.
        let mut bytes = vec![
            b'F', b'W', b'S', 10, 21, 0, 0, 0, // header + length placeholder
            0x00, // 0-bit RECT
            0x00, 24, // frame rate
            1, 0, // frame count
            0x40, 0x00, // ShowFrame
            0x00, 0x00, // End
        ];
        let total = bytes.len() as u32;
        bytes[4..8].copy_from_slice(&total.to_le_bytes());
        bytes
    }

    #[test]
    fn swf_decompression_buffer_deduplication() {
        let bytes = minimal_uncompressed_swf();
        let key = SwfDecompressKey::from_bytes(&bytes);
        let movie_a =
            SwfMovieData::from_data(&bytes, "https://example.test/a.swf".into(), None, None)
                .expect("valid swf a");
        let movie_b =
            SwfMovieData::from_data(&bytes, "https://example.test/b.swf".into(), None, None)
                .expect("valid swf b");
        assert!(Arc::ptr_eq(&movie_a.data, &movie_b.data));

        drop(movie_a);
        drop(movie_b);
        let upgraded = decompressed_swf_cache()
            .lock()
            .unwrap()
            .get(&key)
            .and_then(|entry| entry.data.upgrade());
        assert!(upgraded.is_none());
    }
}
