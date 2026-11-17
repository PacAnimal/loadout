//! Kitty graphics protocol encoder: transmit (direct, shared memory), place, delete.

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use std::collections::{HashMap, VecDeque};
#[cfg(unix)]
use std::ffi::CString;
use std::fmt::Write as _;
use std::io;
use std::sync::atomic::{AtomicU32, Ordering};

use crate::input::GraphicsReply;

/// Maximum base64 payload bytes per escape (protocol limit).
pub const CHUNK: usize = 4096;

static SEQ: AtomicU32 = AtomicU32::new(0);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Format {
    /// 32-bit rgba (`f=32`)
    Rgba,
    /// 24-bit rgb (`f=24`)
    Rgb,
    /// png (`f=100`), no size keys needed
    Png,
}

impl Format {
    fn code(self) -> u32 {
        match self {
            Self::Rgba => 32,
            Self::Rgb => 24,
            Self::Png => 100,
        }
    }
}

/// Where the pixel data travels.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Medium {
    /// base64 inside the escape (`t=d`), chunked
    Direct,
    /// POSIX shared memory (`t=s`); the terminal unlinks it
    SharedMemory,
}

/// Placement options for `a=p` / `a=T`. Zero fields are omitted.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Place {
    /// placement id (`p=`); 0 lets the terminal assign one
    pub placement: u32,
    /// columns and rows to scale into (`c=`, `r=`)
    pub cols: u16,
    pub rows: u16,
    /// pixel offset inside the first cell (`X=`, `Y=`)
    pub x_offset: u16,
    pub y_offset: u16,
    /// stacking order (`z=`); negative draws under text
    pub z: i32,
    /// keep the cursor in place (`C=1`)
    pub no_cursor_move: bool,
    /// source rectangle in image pixels (`x=`, `y=`, `w=`, `h=`); zero width/height = to the edge
    pub src_x: u32,
    pub src_y: u32,
    pub src_w: u32,
    pub src_h: u32,
}

impl Place {
    fn write_keys(&self, out: &mut String) {
        let mut kv = |k: &str, v: i64| {
            if v != 0 {
                let _ = write!(out, ",{k}={v}");
            }
        };
        kv("p", self.placement as i64);
        kv("x", self.src_x as i64);
        kv("y", self.src_y as i64);
        kv("w", self.src_w as i64);
        kv("h", self.src_h as i64);
        kv("c", self.cols as i64);
        kv("r", self.rows as i64);
        kv("X", self.x_offset as i64);
        kv("Y", self.y_offset as i64);
        kv("z", self.z as i64);
        if self.no_cursor_move {
            out.push_str(",C=1");
        }
    }
}

/// Image header for a transmission.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Image {
    /// image id (`i=`), 1..=u32::MAX; re-using an id replaces the image and keeps its placements
    pub id: u32,
    pub width: u32,
    pub height: u32,
    pub format: Format,
    /// payload is zlib compressed (`o=z`)
    pub compressed: bool,
}

impl Image {
    pub fn rgba(id: u32, width: u32, height: u32) -> Self {
        Self {
            id,
            width,
            height,
            format: Format::Rgba,
            compressed: false,
        }
    }

    fn header(&self, place: Option<&Place>, medium: char, size: Option<usize>, quiet: u8) -> String {
        let action = if place.is_some() { 'T' } else { 't' };
        let mut s = format!("a={action},f={},t={medium},i={}", self.format.code(), self.id);
        if self.format != Format::Png {
            let _ = write!(s, ",s={},v={}", self.width, self.height);
        }
        if let Some(n) = size {
            let _ = write!(s, ",S={n}");
        }
        if self.compressed {
            s.push_str(",o=z");
        }
        if let Some(p) = place {
            p.write_keys(&mut s);
        }
        let _ = write!(s, ",q={quiet}");
        s
    }
}

fn apc(control: &str, payload: &str) -> String {
    format!("\x1b_G{control};{payload}\x1b\\")
}

/// Direct transmission: base64 chunks of [`CHUNK`] bytes, `m=1` on all but the last.
pub fn transmit_direct(img: &Image, place: Option<&Place>, data: &[u8]) -> String {
    let b64 = STANDARD.encode(data);
    let header = img.header(place, 'd', None, 2);
    if b64.len() <= CHUNK {
        return apc(&header, &b64);
    }
    let chunks: Vec<&str> = b64
        .as_bytes()
        .chunks(CHUNK)
        .map(|c| std::str::from_utf8(c).unwrap_or(""))
        .collect();
    let last = chunks.len() - 1;
    let mut out = String::with_capacity(b64.len() + chunks.len() * 16 + header.len());
    for (i, chunk) in chunks.iter().enumerate() {
        let m = u8::from(i != last);
        let control = if i == 0 {
            format!("{header},m={m}")
        } else {
            format!("q=2,m={m}")
        };
        out.push_str(&apc(&control, chunk));
    }
    out
}

/// Transmission referencing an already written shared-memory object. Uses `q=1` so a rejected object
/// is reported (and can be unlinked via [`ImageManager::on_reply`]).
pub fn transmit_shm(img: &Image, place: Option<&Place>, name: &str, len: usize) -> String {
    apc(&img.header(place, 's', Some(len), 1), &STANDARD.encode(name))
}

/// Query probing shared-memory support with a 1x1 rgb object called `name`.
pub fn shm_probe(id: u32, name: &str) -> String {
    apc(&format!("i={id},s=1,v=1,a=q,t=s,f=24"), &STANDARD.encode(name))
}

/// Places an already transmitted image at the cursor.
pub fn place(id: u32, place: &Place) -> String {
    let mut s = format!("a=p,i={id}");
    place.write_keys(&mut s);
    s.push_str(",q=2");
    apc(&s, "")
}

/// What to delete. `free` also releases the image data (uppercase `d=`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Delete {
    /// every visible placement
    All { free: bool },
    /// all placements of an image
    Image { id: u32, free: bool },
    /// one placement of an image
    Placement { id: u32, placement: u32, free: bool },
    /// placements intersecting the 1-based cell
    AtCell { x: u16, y: u16, free: bool },
}

pub fn delete(d: Delete) -> String {
    let pick = |c: char, free: bool| if free { c.to_ascii_uppercase() } else { c };
    let control = match d {
        Delete::All { free } => format!("a=d,d={}", pick('a', free)),
        Delete::Image { id, free } => format!("a=d,d={},i={id}", pick('i', free)),
        Delete::Placement { id, placement, free } => format!("a=d,d={},i={id},p={placement}", pick('i', free)),
        Delete::AtCell { x, y, free } => format!("a=d,d={},x={x},y={y}", pick('p', free)),
    };
    apc(&format!("{control},q=2"), "")
}

fn unique_suffix() -> String {
    let pid = std::process::id();
    format!("{pid}-{}", SEQ.fetch_add(1, Ordering::Relaxed))
}

/// A POSIX shared-memory object holding pixel data. Dropping it does not unlink: the terminal does.
#[derive(Debug)]
pub struct SharedMemory {
    name: String,
    len: usize,
}

impl SharedMemory {
    /// Creates a uniquely named object and writes `data` into it.
    pub fn create(data: &[u8]) -> io::Result<Self> {
        // macos limits names to 31 bytes
        let name = format!("/ins-{}", unique_suffix());
        Self::create_named(&name, data)
    }

    #[cfg(not(unix))]
    pub fn create_named(_name: &str, _data: &[u8]) -> io::Result<Self> {
        Err(io::Error::from(io::ErrorKind::Unsupported))
    }

    #[cfg(unix)]
    pub fn create_named(name: &str, data: &[u8]) -> io::Result<Self> {
        let cname = CString::new(name).map_err(|_| io::Error::from(io::ErrorKind::InvalidInput))?;
        let flags = libc::O_CREAT | libc::O_EXCL | libc::O_RDWR;
        // SAFETY: cname is a valid nul-terminated string; mode is passed as the promoted variadic type.
        #[cfg(target_vendor = "apple")]
        let fd = unsafe { libc::shm_open(cname.as_ptr(), flags, 0o600 as libc::c_uint) };
        // SAFETY: cname is a valid nul-terminated string.
        #[cfg(not(target_vendor = "apple"))]
        let fd = unsafe { libc::shm_open(cname.as_ptr(), flags, 0o600 as libc::mode_t) };
        if fd < 0 {
            return Err(io::Error::last_os_error());
        }
        let shm = Self {
            name: name.to_owned(),
            len: data.len(),
        };
        let result = write_fd(fd, data);
        // SAFETY: fd was returned by shm_open and is closed once.
        unsafe { libc::close(fd) };
        match result {
            Ok(()) => Ok(shm),
            Err(e) => {
                shm.unlink();
                Err(e)
            }
        }
    }

    pub fn name(&self) -> &str {
        &self.name
    }

    pub fn len(&self) -> usize {
        self.len
    }

    pub fn is_empty(&self) -> bool {
        self.len == 0
    }

    /// Removes the object; use when the terminal did not take it.
    pub fn unlink(self) {
        unlink_name(&self.name);
    }
}

/// Unlinks a shared-memory name; a missing object (already taken by the terminal) is fine.
#[cfg(unix)]
fn unlink_name(name: &str) {
    if let Ok(c) = CString::new(name) {
        // SAFETY: c is a valid nul-terminated string.
        unsafe { libc::shm_unlink(c.as_ptr()) };
    }
}

#[cfg(not(unix))]
fn unlink_name(_name: &str) {}

/// The object still exists, i.e. the terminal has not read (and unlinked) it yet.
#[cfg(unix)]
fn shm_exists(name: &str) -> bool {
    let Ok(c) = CString::new(name) else {
        return false;
    };
    // SAFETY: c is a valid nul-terminated string; the fd is closed right away.
    #[cfg(target_vendor = "apple")]
    let fd = unsafe { libc::shm_open(c.as_ptr(), libc::O_RDONLY) };
    // SAFETY: as above.
    #[cfg(not(target_vendor = "apple"))]
    let fd = unsafe { libc::shm_open(c.as_ptr(), libc::O_RDONLY, 0) };
    if fd >= 0 {
        // SAFETY: fd was just opened and is closed once.
        unsafe { libc::close(fd) };
    }
    fd >= 0
}

#[cfg(not(unix))]
fn shm_exists(_name: &str) -> bool {
    false
}

#[cfg(unix)]
fn write_fd(fd: libc::c_int, data: &[u8]) -> io::Result<()> {
    let len = data.len().max(1);
    // SAFETY: fd is an open shm descriptor.
    if unsafe { libc::ftruncate(fd, len as libc::off_t) } < 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: mapping a fresh object of `len` bytes, shared and writable.
    let ptr = unsafe {
        libc::mmap(
            std::ptr::null_mut(),
            len,
            libc::PROT_READ | libc::PROT_WRITE,
            libc::MAP_SHARED,
            fd,
            0,
        )
    };
    if ptr == libc::MAP_FAILED {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: ptr maps at least data.len() writable bytes that do not overlap data; unmapped once.
    unsafe {
        std::ptr::copy_nonoverlapping(data.as_ptr(), ptr.cast::<u8>(), data.len());
        libc::munmap(ptr, len);
    }
    Ok(())
}

/// rgba bytes as `format` sends them: `Rgb` drops the alpha bytes.
fn pack(rgba: &[u8], format: Format) -> std::borrow::Cow<'_, [u8]> {
    match format {
        Format::Rgb => rgba
            .as_chunks::<4>()
            .0
            .iter()
            .flat_map(|p| [p[0], p[1], p[2]])
            .collect::<Vec<u8>>()
            .into(),
        _ => rgba.into(),
    }
}

/// Tracks image ids and their last uploaded size; picks the best medium with fallback to direct.
#[derive(Debug)]
pub struct ImageManager {
    medium: Medium,
    next_id: u32,
    sizes: HashMap<u32, (u32, u32)>,
    /// shm objects sent per image id, oldest first, that may still exist. The terminal reads them
    /// in order and unlinks each one it maps; only refusals are answered (`q=1`) and they do not say
    /// which object. So a gone object counts as read, and one that survives a newer gone object was
    /// skipped or refused and is unlinked.
    shm_names: HashMap<u32, VecDeque<String>>,
    /// shared memory refused locally (tests: simulate a full or missing /dev/shm)
    shm_broken: bool,
}

impl ImageManager {
    pub fn new(medium: Medium) -> Self {
        Self {
            medium,
            next_id: 1,
            sizes: HashMap::new(),
            shm_names: HashMap::new(),
            shm_broken: false,
        }
    }

    /// Shared memory when the terminal supports it, else direct.
    pub fn for_caps(caps: &crate::caps::Caps) -> Self {
        Self::new(if caps.graphics_shm {
            Medium::SharedMemory
        } else {
            Medium::Direct
        })
    }

    pub fn medium(&self) -> Medium {
        self.medium
    }

    /// Allocates a fresh image id.
    pub fn alloc(&mut self) -> u32 {
        let id = self.next_id;
        self.next_id = self.next_id.checked_add(1).unwrap_or(1);
        id
    }

    /// Last uploaded `(width, height)` of an image.
    pub fn size(&self, id: u32) -> Option<(u32, u32)> {
        self.sizes.get(&id).copied()
    }

    /// Escape bytes uploading rgba `data` as image `id` (replacing any previous data) and optionally placing it.
    pub fn upload(&mut self, id: u32, width: u32, height: u32, data: &[u8], place: Option<&Place>) -> String {
        self.upload_as(id, width, height, data, Format::Rgba, place)
    }

    /// Like [`ImageManager::upload`] for rgba `data` sent as `format`: `Rgb` drops the alpha bytes
    /// (use it for opaque images). Direct transmissions are zlib compressed (`o=z`); shared memory
    /// stays raw, the terminal maps it locally.
    pub fn upload_as(
        &mut self,
        id: u32,
        width: u32,
        height: u32,
        rgba: &[u8],
        format: Format,
        place: Option<&Place>,
    ) -> String {
        let data = pack(rgba, format);
        let out = match self.medium {
            Medium::SharedMemory => self.transmit_via_shm(id, width, height, &data, format, place).ok(),
            Medium::Direct => None,
        };
        self.sizes.insert(id, (width, height));
        out.unwrap_or_else(|| Self::transmit_compressed(id, width, height, &data, format, place))
    }

    /// Like [`ImageManager::upload_as`] but always direct (base64), whatever the medium, compressed
    /// fast ([`crate::zlib::compress_fast`]): for images re-sent many times a second.
    pub fn upload_direct(
        &mut self,
        id: u32,
        width: u32,
        height: u32,
        rgba: &[u8],
        format: Format,
        place: Option<&Place>,
    ) -> String {
        let data = pack(rgba, format);
        self.sizes.insert(id, (width, height));
        let img = Image {
            format,
            compressed: true,
            ..Image::rgba(id, width, height)
        };
        transmit_direct(&img, place, &crate::zlib::compress_fast(&data))
    }

    fn transmit_compressed(
        id: u32,
        width: u32,
        height: u32,
        data: &[u8],
        format: Format,
        place: Option<&Place>,
    ) -> String {
        let img = Image {
            format,
            compressed: true,
            ..Image::rgba(id, width, height)
        };
        transmit_direct(&img, place, &crate::zlib::compress(data))
    }

    /// Like [`ImageManager::upload_as`] but only over shared memory: an error when the object can't
    /// be created, so the caller can choose a cheaper fallback than a direct upload.
    pub fn upload_shm(
        &mut self,
        id: u32,
        width: u32,
        height: u32,
        rgba: &[u8],
        format: Format,
        place: Option<&Place>,
    ) -> io::Result<String> {
        let data = pack(rgba, format);
        let out = self.transmit_via_shm(id, width, height, &data, format, place)?;
        self.sizes.insert(id, (width, height));
        Ok(out)
    }

    // earlier objects of this id are left alone: the terminal may not have read them yet and unlinks
    // them itself; refused ones are released by `prune` once a newer one is read, or by remove/clear
    fn transmit_via_shm(
        &mut self,
        id: u32,
        width: u32,
        height: u32,
        data: &[u8],
        format: Format,
        place: Option<&Place>,
    ) -> io::Result<String> {
        if self.shm_broken {
            return Err(io::Error::from(io::ErrorKind::Unsupported));
        }
        let shm = SharedMemory::create(data)?;
        let img = Image {
            format,
            ..Image::rgba(id, width, height)
        };
        let esc = transmit_shm(&img, place, shm.name(), shm.len());
        self.prune(id);
        self.shm_names.entry(id).or_default().push_back(shm.name);
        Ok(esc)
    }

    /// Forgets the objects of `id` the terminal has read (they no longer exist) and unlinks the ones
    /// it passed over: reads are in order, so an object older than a read one will never be read.
    fn prune(&mut self, id: u32) {
        let Some(q) = self.shm_names.get_mut(&id) else {
            return;
        };
        let exists: Vec<bool> = q.iter().map(|n| shm_exists(n)).collect();
        let newest_read = exists.iter().rposition(|e| !e);
        let mut i = 0;
        q.retain(|n| {
            let (alive, older) = (exists[i], newest_read.is_some_and(|r| i < r));
            i += 1;
            if alive && older {
                unlink_name(n);
            }
            alive && !older
        });
        if q.is_empty() {
            self.shm_names.remove(&id);
        }
    }

    /// Gives up on every outstanding object of `id`: unlinks them. For a terminal that stopped reading;
    /// one it reaches later fails to open, which is answered like any refusal.
    pub fn abandon_shm(&mut self, id: u32) {
        for name in self.shm_names.remove(&id).into_iter().flatten() {
            unlink_name(&name);
        }
    }

    /// Shared-memory objects sent for `id` that the terminal has not read yet.
    pub fn outstanding_shm(&mut self, id: u32) -> usize {
        self.prune(id);
        self.shm_names.get(&id).map_or(0, VecDeque::len)
    }

    /// Reads every outstanding object of `id` the way a terminal does (unlinks it), for tests that
    /// have no terminal; the queue then empties on the next look.
    #[doc(hidden)]
    pub fn simulate_terminal_read(&mut self, id: u32) {
        for name in self.shm_names.get(&id).into_iter().flatten() {
            unlink_name(name);
        }
        self.prune(id);
    }

    /// Makes every shared-memory object creation fail, as with a full or missing `/dev/shm`.
    #[doc(hidden)]
    pub fn simulate_shm_failure(&mut self, broken: bool) {
        self.shm_broken = broken;
    }

    /// Feeds a graphics reply. An error names no object, so nothing is unlinked: it only prunes, and the
    /// refused object is released once a newer one of the id is read, or by remove and clear.
    /// Returns true when the reply belonged to an image of this manager.
    pub fn on_reply(&mut self, reply: &GraphicsReply) -> bool {
        let Some(id) = reply.id else {
            return false;
        };
        // a refusal does not say which object: unlinking a guess could drop an unread frame. Refused
        // objects are released once a newer one is read (`prune`), or by remove and clear
        if !reply.ok {
            self.prune(id);
        }
        self.sizes.contains_key(&id)
    }

    /// Newest shared-memory name sent for `id` that may still exist (not known to be consumed).
    pub fn pending_shm(&self, id: u32) -> Option<&str> {
        self.shm_names.get(&id).and_then(VecDeque::back).map(String::as_str)
    }

    /// Removes an image and frees its data.
    pub fn remove(&mut self, id: u32) -> String {
        self.sizes.remove(&id);
        for name in self.shm_names.remove(&id).into_iter().flatten() {
            unlink_name(&name);
        }
        delete(Delete::Image { id, free: true })
    }

    /// Frees every image this manager uploaded.
    pub fn clear(&mut self) -> String {
        for name in self.shm_names.drain().flat_map(|(_, q)| q) {
            unlink_name(&name);
        }
        let mut ids: Vec<u32> = self.sizes.drain().map(|(id, _)| id).collect();
        ids.sort_unstable();
        ids.into_iter()
            .map(|id| delete(Delete::Image { id, free: true }))
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn small_direct_transmit_is_one_escape() {
        let img = Image::rgba(7, 1, 1);
        assert_eq!(
            transmit_direct(&img, None, &[1, 2, 3, 4]),
            "\x1b_Ga=t,f=32,t=d,i=7,s=1,v=1,q=2;AQIDBA==\x1b\\"
        );
    }

    #[test]
    fn direct_transmit_and_place_keys() {
        let img = Image::rgba(3, 2, 1);
        let p = Place {
            placement: 9,
            cols: 10,
            rows: 4,
            x_offset: 2,
            y_offset: 5,
            z: -1,
            no_cursor_move: true,
            ..Place::default()
        };
        assert_eq!(
            transmit_direct(&img, Some(&p), &[0; 8]),
            "\x1b_Ga=T,f=32,t=d,i=3,s=2,v=1,p=9,c=10,r=4,X=2,Y=5,z=-1,C=1,q=2;AAAAAAAAAAA=\x1b\\"
        );
    }

    #[test]
    fn chunking_at_4096() {
        // 3072 raw bytes = exactly 4096 base64 bytes: one escape
        let one = transmit_direct(&Image::rgba(1, 768, 1), None, &[0; 3072]);
        assert_eq!(one.matches("\x1b_G").count(), 1);
        assert!(!one.contains("m="));

        // 3073 bytes = 4100 base64 bytes: two chunks
        let two = transmit_direct(&Image::rgba(1, 1, 1), None, &[0; 3073]);
        let parts: Vec<&str> = two.split("\x1b\\").filter(|s| !s.is_empty()).collect();
        assert_eq!(parts.len(), 2);
        let (c0, p0) = parts[0].split_once(';').unwrap();
        assert_eq!(c0, "\x1b_Ga=t,f=32,t=d,i=1,s=1,v=1,q=2,m=1");
        assert_eq!(p0.len(), 4096);
        let (c1, p1) = parts[1].split_once(';').unwrap();
        assert_eq!(c1, "\x1b_Gq=2,m=0");
        assert_eq!(p1.len(), 4);

        let many = transmit_direct(&Image::rgba(1, 1, 1), None, &[0; 3072 * 3]);
        assert_eq!(many.matches("m=1").count(), 2);
        assert_eq!(many.matches("m=0").count(), 1);
        let payload: String = many
            .split("\x1b\\")
            .filter_map(|s| s.split_once(';').map(|(_, p)| p))
            .collect();
        assert_eq!(STANDARD.decode(payload).unwrap().len(), 3072 * 3);
    }

    #[test]
    fn shm_transmit_reports_errors() {
        let img = Image::rgba(5, 2, 2);
        assert_eq!(
            transmit_shm(&img, None, "/ins-1-0", 16),
            "\x1b_Ga=t,f=32,t=s,i=5,s=2,v=2,S=16,q=1;L2lucy0xLTA=\x1b\\"
        );
        assert_eq!(
            transmit_shm(&img, Some(&Place::default()), "/a", 16),
            "\x1b_Ga=T,f=32,t=s,i=5,s=2,v=2,S=16,q=1;L2E=\x1b\\"
        );
    }

    #[test]
    fn png_omits_size() {
        let img = Image {
            id: 2,
            width: 0,
            height: 0,
            format: Format::Png,
            compressed: false,
        };
        assert_eq!(
            transmit_direct(&img, None, b"x"),
            "\x1b_Ga=t,f=100,t=d,i=2,q=2;eA==\x1b\\"
        );
    }

    #[test]
    fn place_escape() {
        let p = Place {
            placement: 2,
            cols: 20,
            rows: 5,
            no_cursor_move: true,
            ..Place::default()
        };
        assert_eq!(place(4, &p), "\x1b_Ga=p,i=4,p=2,c=20,r=5,C=1,q=2;\x1b\\");
        assert_eq!(place(4, &Place::default()), "\x1b_Ga=p,i=4,q=2;\x1b\\");
        let src = Place {
            placement: 1,
            src_x: 12,
            src_w: 300,
            cols: 30,
            rows: 4,
            ..Place::default()
        };
        assert_eq!(place(4, &src), "\x1b_Ga=p,i=4,p=1,x=12,w=300,c=30,r=4,q=2;\x1b\\");
    }

    #[test]
    fn rgb_compressed_direct_upload() {
        let mut m = ImageManager::new(Medium::Direct);
        let id = m.alloc();
        let rgba: Vec<u8> = (0..64 * 64).flat_map(|_| [0x28, 0x0d, 0x05, 0xff]).collect();
        let esc = m.upload_as(id, 64, 64, &rgba, Format::Rgb, None);
        assert!(esc.starts_with("\x1b_Ga=t,f=24,t=d,i=1,s=64,v=64,o=z,q=2"), "{esc}");
        // 12 KiB of flat rgb fits one small escape
        assert_eq!(esc.matches("\x1b_G").count(), 1);
        assert!(esc.len() < 400, "{}", esc.len());
        let payload = esc.split_once(';').unwrap().1.trim_end_matches("\x1b\\");
        let z = STANDARD.decode(payload).unwrap();
        assert_eq!(&z[..2], &[0x78, 0x9c]);
    }

    #[test]
    fn delete_escapes() {
        assert_eq!(
            delete(Delete::Image { id: 4, free: false }),
            "\x1b_Ga=d,d=i,i=4,q=2;\x1b\\"
        );
        assert_eq!(
            delete(Delete::Image { id: 4, free: true }),
            "\x1b_Ga=d,d=I,i=4,q=2;\x1b\\"
        );
        assert_eq!(
            delete(Delete::Placement {
                id: 4,
                placement: 2,
                free: false
            }),
            "\x1b_Ga=d,d=i,i=4,p=2,q=2;\x1b\\"
        );
        assert_eq!(delete(Delete::All { free: true }), "\x1b_Ga=d,d=A,q=2;\x1b\\");
        assert_eq!(
            delete(Delete::AtCell {
                x: 3,
                y: 4,
                free: false
            }),
            "\x1b_Ga=d,d=p,x=3,y=4,q=2;\x1b\\"
        );
    }

    #[test]
    fn shm_probe_escape() {
        assert_eq!(shm_probe(32, "/x"), "\x1b_Gi=32,s=1,v=1,a=q,t=s,f=24;L3g=\x1b\\");
    }

    #[test]
    #[cfg(unix)]
    fn manager_shm_unlinks_rejected_and_leftover_objects() {
        let mut m = ImageManager::new(Medium::SharedMemory);
        let id = m.alloc();
        let esc = m.upload(id, 1, 1, &[1, 2, 3, 4], None);
        assert!(esc.contains(",t=s,") && esc.contains(",q=1;"));
        let first = m.pending_shm(id).unwrap().to_owned();
        assert!(shm_exists(&first));

        // a new upload for the same id leaves the previous object to the terminal
        m.upload(id, 1, 1, &[1, 2, 3, 4], None);
        let second = m.pending_shm(id).unwrap().to_owned();
        assert_ne!(first, second);
        assert!(shm_exists(&first));
        assert_eq!(m.outstanding_shm(id), 2);
        // the terminal reads the first: it is no longer outstanding
        unlink_name(&first);
        assert_eq!(m.outstanding_shm(id), 1);

        // an error reply is ours, but names no object: the newest stays for the terminal
        let err = GraphicsReply {
            id: Some(id),
            number: None,
            placement: None,
            ok: false,
            message: "EBADF:bad".into(),
        };
        assert!(m.on_reply(&err));
        assert!(shm_exists(&second));
        assert!(!m.on_reply(&GraphicsReply { id: Some(999), ..err }));
        m.clear();
        assert!(!shm_exists(&second));
    }

    #[cfg(unix)]
    fn refusal(id: u32) -> GraphicsReply {
        GraphicsReply {
            id: Some(id),
            number: None,
            placement: None,
            ok: false,
            message: "EBADF:bad".into(),
        }
    }

    #[cfg(unix)]
    fn sent(m: &mut ImageManager, id: u32, n: usize) -> Vec<String> {
        (0..n)
            .map(|_| {
                m.upload(id, 1, 1, &[1, 2, 3, 4], None);
                m.pending_shm(id).unwrap().to_owned()
            })
            .collect()
    }

    #[test]
    #[cfg(unix)]
    fn refused_before_opening_is_released_once_a_newer_one_is_read() {
        // four steps in flight; the terminal reads the first, refuses the second without opening it
        // (it stays), and has not got to the third and fourth
        let mut m = ImageManager::new(Medium::SharedMemory);
        let id = m.alloc();
        let names = sent(&mut m, id, 4);
        unlink_name(&names[0]);
        m.on_reply(&refusal(id));
        assert!(names[1..].iter().all(|n| shm_exists(n)), "a refusal unlinks nothing");
        assert_eq!(m.outstanding_shm(id), 3);
        // the terminal reads the third: the second was passed over and is released
        unlink_name(&names[2]);
        assert_eq!(m.outstanding_shm(id), 1);
        assert!(!shm_exists(&names[1]), "the skipped object is released");
        assert!(shm_exists(&names[3]), "the unread newest stays for the terminal");
        assert_eq!(m.pending_shm(id), Some(names[3].as_str()));
        m.clear();
        assert!(!shm_exists(&names[3]));
    }

    #[test]
    #[cfg(unix)]
    fn refused_after_mapping_keeps_the_next_unread_object() {
        // the terminal maps (and unlinks) the first, then refuses it (short data, out of memory):
        // the refused object is already gone and the next, still unread, must survive the reply
        let mut m = ImageManager::new(Medium::SharedMemory);
        let id = m.alloc();
        let names = sent(&mut m, id, 3);
        unlink_name(&names[0]);
        m.on_reply(&refusal(id));
        assert!(shm_exists(&names[1]) && shm_exists(&names[2]), "unread frames are kept");
        assert_eq!(m.outstanding_shm(id), 2);
        m.on_reply(&refusal(id));
        assert_eq!(m.outstanding_shm(id), 2, "repeated replies change nothing");
        m.clear();
    }

    #[test]
    #[cfg(unix)]
    fn remove_and_clear_unlink_every_outstanding_object() {
        let mut m = ImageManager::new(Medium::SharedMemory);
        let (a, b) = (m.alloc(), m.alloc());
        let mut sent = |id| {
            (0..3)
                .map(|_| {
                    m.upload(id, 1, 1, &[1, 2, 3, 4], None);
                    m.pending_shm(id).unwrap().to_owned()
                })
                .collect::<Vec<_>>()
        };
        let (na, nb) = (sent(a), sent(b));
        assert!(na.iter().chain(&nb).all(|n| shm_exists(n)));
        m.remove(a);
        assert!(na.iter().all(|n| !shm_exists(n)), "remove: every object of the id");
        assert!(nb.iter().all(|n| shm_exists(n)));
        m.clear();
        assert!(nb.iter().all(|n| !shm_exists(n)), "clear: every object");
        assert_eq!(m.outstanding_shm(b), 0);
    }

    #[test]
    fn shm_failure_is_reported_and_upload_falls_back() {
        let mut m = ImageManager::new(Medium::SharedMemory);
        m.simulate_shm_failure(true);
        let id = m.alloc();
        assert!(m.upload_shm(id, 1, 1, &[1, 2, 3, 4], Format::Rgba, None).is_err());
        assert!(m.upload(id, 1, 1, &[1, 2, 3, 4], None).contains(",t=d,"));
        assert_eq!(m.outstanding_shm(id), 0);
        // and a direct upload never tries shared memory
        m.simulate_shm_failure(false);
        assert!(
            m.upload_direct(id, 1, 1, &[1, 2, 3, 4], Format::Rgb, None)
                .starts_with("\x1b_Ga=t,f=24,t=d,")
        );
        assert_eq!(m.outstanding_shm(id), 0);
    }

    #[test]
    fn manager_ids_sizes_and_replace() {
        let mut m = ImageManager::new(Medium::Direct);
        let a = m.alloc();
        let b = m.alloc();
        assert_eq!((a, b), (1, 2));
        let first = m.upload(a, 1, 1, &[0; 4], None);
        let again = m.upload(a, 2, 1, &[0; 8], None);
        assert!(first.contains(",i=1,s=1,v=1,o=z,"));
        assert!(again.contains(",i=1,s=2,v=1,o=z,"));
        assert_eq!(m.size(a), Some((2, 1)));
        assert_eq!(m.size(b), None);
        m.upload(b, 1, 1, &[0; 4], None);
        assert_eq!(m.remove(a), "\x1b_Ga=d,d=I,i=1,q=2;\x1b\\");
        assert_eq!(m.size(a), None);
        assert_eq!(m.clear(), "\x1b_Ga=d,d=I,i=2,q=2;\x1b\\");
        assert_eq!(m.clear(), "");
    }
}
