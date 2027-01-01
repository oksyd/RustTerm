//! RDP drive requests on one bounded worker, confined to open directory handles.
mod locks;
use super::{RdpError, Result};
use crate::config::RdpSharedFolder;
#[cfg(target_os = "linux")]
#[path = "shared_drives/linux.rs"]
mod platform;
#[cfg(windows)]
#[path = "shared_drives/windows.rs"]
mod platform;
use platform::{Enumeration, status};
use rustrdp::{DriveCompletion, DriveLock, DriveRange, DriveRequest};
use std::{
    collections::{BTreeMap, HashMap},
    fs::File,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
};
use tokio::sync::{mpsc, watch};

const DENIED: u32 = 0xc0000022;
const INVALID: u32 = 0xc000000d;
const NOT_SUPPORTED: u32 = 0xc00000bb;
const NOT_FOUND: u32 = 0xc000000f;
const NOTIFY_ENUM_DIR: u32 = 0x10c;
const NO_MORE: u32 = 0x80000006;
const MAX_IO: usize = 1024 * 1024 - 64;
// Match rustrdp's pending device-request limit so every accepted IRP fits,
// including CLOSE, while the worker waits for completion capacity.
const MAX_PENDING_REQUESTS: usize = 256;
const MAX_OPEN_FILES: u32 = 256;
type IoResult<T> = std::result::Result<T, u32>;

#[derive(Clone, Default)]
struct Mounts {
    generation: u64,
    roots: BTreeMap<u32, Arc<Root>>,
}

pub(super) struct SharedDrives {
    mounts: watch::Sender<Mounts>,
    requests: mpsc::Sender<DriveRequest>,
    pub completions: mpsc::Receiver<DriveCompletion>,
}
impl SharedDrives {
    pub fn new(config: &[RdpSharedFolder], locked: Arc<AtomicBool>) -> Result<Self> {
        let roots = (1..)
            .zip(config.iter().cloned())
            .map(|(id, folder)| Ok((id, Arc::new(Root::new(folder)?))))
            .collect::<Result<_>>()?;
        let (mounts, updates) = watch::channel(Mounts {
            roots,
            generation: 0,
        });
        let (requests, rx) = mpsc::channel(MAX_PENDING_REQUESTS);
        let (tx, completions) = mpsc::channel(64);
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_time()
            .build()
            .map_err(|_| RdpError::Runtime)?;
        std::thread::Builder::new()
            .name("rustterm-rdp-drives".into())
            .spawn(move || runtime.block_on(Worker::run(updates, locked, rx, tx)))
            .map_err(|_| RdpError::Runtime)?;
        Ok(Self {
            mounts,
            requests,
            completions,
        })
    }

    pub fn attach(
        &mut self,
        session: &mut rustrdp::Session,
        mut root: Root,
    ) -> rustrdp::Result<Vec<rustrdp::Event>> {
        let name = self.next_name(&root.folder.path)?;
        let events = session.attach_drive(name.clone())?;
        let id = events
            .iter()
            .find_map(|event| match event {
                rustrdp::Event::Drives(state) => state.devices.last().copied(),
                _ => None,
            })
            .ok_or(rustrdp::Error::Invalid("missing shared drive ID"))?;
        root.folder.name = name;
        self.mounts.send_modify(|state| {
            state.roots.insert(id, Arc::new(root));
        });
        Ok(events)
    }

    fn next_name(&self, path: &std::path::Path) -> rustrdp::Result<String> {
        let mounts = self.mounts.borrow();
        if mounts.roots.values().any(|root| root.folder.path == path) {
            return Err(rustrdp::Error::Unsupported("folder already shared"));
        }
        RdpSharedFolder::next_name(mounts.roots.values().map(|root| &root.folder))
            .ok_or(rustrdp::Error::Limit("shared folders"))
    }

    pub fn synchronize(&mut self, state: &rustrdp::DriveList) -> Vec<(u32, RdpSharedFolder)> {
        self.mounts.send_modify(|mounts| {
            mounts.generation = state.generation;
            mounts.roots.retain(|id, _| state.devices.contains(id));
        });
        self.mounts
            .borrow()
            .roots
            .iter()
            .map(|(&id, root)| (id, root.folder.clone()))
            .collect()
    }

    pub fn request(&self, request: DriveRequest) -> Result<()> {
        self.requests
            .try_send(request)
            .map_err(|error| match error {
                mpsc::error::TrySendError::Full(_) => RdpError::Limit("drive request queue"),
                mpsc::error::TrySendError::Closed(_) => RdpError::FileUnavailable,
            })
    }
}

pub(super) struct Root {
    file: File,
    folder: RdpSharedFolder,
}
impl Root {
    pub fn open(path: std::path::PathBuf) -> Result<Self> {
        if !path.is_absolute() {
            return Err(RdpError::FileUnavailable);
        }
        Self::new(RdpSharedFolder {
            path,
            name: String::new(),
            read_only: true,
        })
    }
    fn new(folder: RdpSharedFolder) -> Result<Self> {
        let file = platform::open_root(&folder.path).map_err(|_| RdpError::FileUnavailable)?;
        Ok(Self { file, folder })
    }
}
struct Handle {
    file: File,
    path: String,
    device: u32,
    delete: bool,
    write: bool,
    list_directory: bool,
    desired: u32,
    #[cfg(target_os = "linux")]
    sharing: u32,
    locks: Vec<(DriveRange, bool)>,
    enumeration: Option<(Enumeration, String)>,
}
struct OpenEntry<'a> {
    path: &'a str,
    access: u32,
    sharing: u32,
    disposition: u32,
    options: u32,
    #[cfg(windows)]
    desired: u32,
}
struct Volume {
    total: u64,
    available: u64,
    free: u64,
    sectors: u32,
    bytes: u32,
}
struct FileInfo {
    times: [u64; 4],
    attributes: u32,
    size: u64,
    allocated: u64,
    links: u32,
}
enum Pending {
    Watch(platform::Watch),
    Lock(DriveLock),
}

struct Worker {
    mounts: Mounts,
    handles: HashMap<u32, Handle>,
    pending: Vec<(DriveRequest, Pending)>,
}

fn completion(request: &DriveRequest, result: IoResult<Vec<u8>>) -> DriveCompletion {
    let (status, data) = match result {
        Ok(data) => (0, data),
        Err(status) => (status, error_body(request)),
    };
    DriveCompletion {
        generation: request.generation,
        device_id: request.device_id,
        completion_id: request.completion_id,
        status,
        data,
    }
}

impl Worker {
    async fn run(
        mut updates: watch::Receiver<Mounts>,
        locked: Arc<AtomicBool>,
        mut rx: mpsc::Receiver<DriveRequest>,
        tx: mpsc::Sender<DriveCompletion>,
    ) {
        let mut worker = Self {
            mounts: updates.borrow_and_update().clone(),
            handles: HashMap::new(),
            pending: Vec::new(),
        };
        // Never block CLOSE or UNLOCK behind a waiting lock or a watch.
        let mut tick = tokio::time::interval(std::time::Duration::from_millis(50));
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        loop {
            tokio::select! {
                biased;
                changed = updates.changed() => {
                    if changed.is_err() { break; }
                    worker.update_mounts(updates.borrow_and_update().clone());
                }
                _ = tick.tick(), if !worker.pending.is_empty() => {
                    worker.poll_pending(&locked, None, &tx).await;
                }
                request = rx.recv() => {
                    let Some(request) = request else { break };
                    // A mount update may have arrived between the two select polls.
                    match updates.has_changed() {
                        Ok(true) => worker.update_mounts(updates.borrow_and_update().clone()),
                        Ok(false) => {}
                        Err(_) => break,
                    }
                    if worker.mounts.generation != 0 && worker.mounts.generation != request.generation {
                        continue;
                    }
                    let result = if locked.load(Ordering::Acquire) && request.major != 2 {
                        Err(DENIED)
                    } else if request.major == 17 || (request.major, request.minor) == (12, 2) {
                        match worker.begin(&request) {
                            Ok(Some(pending)) => {
                                worker.pending.push((request, pending));
                                continue;
                            }
                            Ok(None) => Ok(vec![0;5]),
                            Err(status) => Err(status)
                        }
                    } else {
                        if request.major == 2 {
                            worker.poll_pending(&locked, Some((request.device_id, request.file_id)), &tx).await;
                        }
                        worker.process(&request)
                    };
                    if tx.send(completion(&request, result)).await.is_err() { break; }
                }
            }
        }
    }

    fn update_mounts(&mut self, mounts: Mounts) {
        if self.mounts.generation != mounts.generation {
            self.handles.clear();
            self.pending.clear();
        } else {
            self.handles
                .retain(|_, handle| mounts.roots.contains_key(&handle.device));
            self.pending
                .retain(|(request, _)| mounts.roots.contains_key(&request.device_id));
        }
        self.mounts = mounts;
    }

    fn begin(&mut self, request: &DriveRequest) -> IoResult<Option<Pending>> {
        if request.major == 17 {
            let lock = request.lock_request().map_err(|_| INVALID)?;
            return match locks::apply(&mut self.handles, request, &lock) {
                Ok(()) => Ok(None),
                Err(locks::BUSY) if matches!(lock, DriveLock::Acquire { wait: true, .. }) => {
                    if self.pending.len() >= MAX_PENDING_REQUESTS / 2 {
                        return Err(0xc000009a);
                    }
                    Ok(Some(Pending::Lock(lock)))
                }
                Err(status) => Err(status),
            };
        }
        self.watch(request).map(Pending::Watch).map(Some)
    }

    fn watch(&self, request: &DriveRequest) -> IoResult<platform::Watch> {
        if self
            .pending
            .iter()
            .filter(|(_, op)| matches!(op, Pending::Watch(_)))
            .count()
            >= 32
        {
            return Err(0xc000009a); // STATUS_INSUFFICIENT_RESOURCES
        }
        let handle = self
            .handles
            .get(&request.file_id)
            .filter(|h| h.device == request.device_id)
            .ok_or(0xc0000008u32)?;
        if !handle.list_directory || !handle.file.metadata().map_err(status)?.is_dir() {
            return Err(DENIED);
        }
        let mut r = Reader::new(&request.data);
        let subtree = r.u8()? != 0;
        let filter = r.u32()?;
        r.take(27)?;
        r.end()?;
        if filter == 0 || filter & !0xfff != 0 {
            return Err(INVALID);
        }
        platform::Watch::new(&handle.file, subtree, filter)
    }

    async fn poll_pending(
        &mut self,
        locked: &AtomicBool,
        close: Option<(u32, u32)>,
        tx: &mpsc::Sender<DriveCompletion>,
    ) {
        let mut index = 0;
        while let Some((request, pending)) = self.pending.get_mut(index) {
            let result = match close {
                Some(id) if id == (request.device_id, request.file_id) => Some(Err(0xc0000120)),
                Some(_) => None,
                None if locked.load(Ordering::Acquire) => Some(Err(DENIED)),
                None => match pending {
                    Pending::Watch(watch) => watch.poll().map(|r| r.map(sized)),
                    Pending::Lock(lock) => match locks::apply(&mut self.handles, request, lock) {
                        Err(locks::BUSY) => None,
                        result => Some(result.map(|()| vec![0; 5])),
                    },
                },
            };
            if let Some(result) = result {
                let data = if result.is_ok() && locked.load(Ordering::Acquire) {
                    Err(DENIED)
                } else {
                    result
                };
                let response = completion(request, data);
                self.pending.remove(index);
                if tx.send(response).await.is_err() {
                    break;
                }
            } else {
                index += 1;
            }
        }
    }

    fn process(&mut self, request: &DriveRequest) -> IoResult<Vec<u8>> {
        let root = self.mounts.roots.get(&request.device_id).ok_or(INVALID)?;
        let mut r = Reader::new(&request.data);
        if request.major == 0 {
            return self.create(request, &mut r);
        }
        let handle = self
            .handles
            .get(&request.file_id)
            .filter(|h| h.device == request.device_id)
            .ok_or(0xc0000008u32)?;
        match request.major {
            2 => {
                let handle = self.handles.remove(&request.file_id).ok_or(INVALID)?;
                if handle.delete {
                    platform::remove(root, &handle)?;
                }
                Ok(vec![0; 5])
            }
            3 => {
                let length = r.u32()? as usize;
                let offset = r.u64()?;
                r.take(20)?;
                if length > MAX_IO || offset > i64::MAX as u64 {
                    return Err(INVALID);
                }
                self.check_io(handle, offset, length, false)?;
                let mut data = vec![0; length];
                let n = platform::read_at(&handle.file, &mut data, offset).map_err(status)?;
                data.truncate(n);
                Ok(sized(data))
            }
            4 => {
                if root.folder.read_only || !handle.write {
                    return Err(DENIED);
                }
                let length = r.u32()? as usize;
                let offset = r.u64()?;
                r.take(20)?;
                if length > MAX_IO
                    || offset
                        .checked_add(length as u64)
                        .is_none_or(|end| end > i64::MAX as u64)
                {
                    return Err(INVALID);
                }
                let data = r.take(length)?;
                r.end()?;
                self.check_io(handle, offset, length, true)?;
                platform::write_at(&handle.file, data, offset).map_err(status)?;
                let mut reply = (length as u32).to_le_bytes().to_vec();
                reply.push(0);
                Ok(reply)
            }
            5 => {
                let class = r.u32()?;
                let meta = platform::metadata(&handle.file)?;
                let data = match class {
                    4 => basic_info(&meta),
                    5 => standard_info(&meta, handle.delete),
                    35 => {
                        let mut b = meta.attributes.to_le_bytes().to_vec();
                        b.extend_from_slice(&0u32.to_le_bytes());
                        b
                    }
                    _ => return Err(NOT_SUPPORTED),
                };
                Ok(sized(data))
            }
            6 => {
                let handle = self.handles.get_mut(&request.file_id).ok_or(INVALID)?;
                if root.folder.read_only {
                    return Err(DENIED);
                }
                let class = r.u32()?;
                let length = r.u32()? as usize;
                r.take(24)?;
                let mut data = Reader::new(r.take(length)?);
                r.end()?;
                match class {
                    4 => {
                        let times = [data.u64()?, data.u64()?, data.u64()?, data.u64()?];
                        platform::set_basic(&handle.file, times, data.u32()?)?;
                    }
                    13 => {
                        if handle.desired & 4 == 0 {
                            return Err(DENIED);
                        }
                        // MS-RDPEFS 2.2.3.3.9 implies DeletePending for an empty buffer.
                        let delete = length == 0 || data.u8()? != 0;
                        if delete && handle.path == "." {
                            return Err(DENIED);
                        }
                        handle.delete = delete;
                    }
                    19 | 20 => {
                        if !handle.write {
                            return Err(DENIED);
                        }
                        let size = data.u64()?;
                        if size > i64::MAX as u64 {
                            return Err(INVALID);
                        }
                        if class == 20 || size < handle.file.metadata().map_err(status)?.len() {
                            handle.file.set_len(size).map_err(status)?;
                        }
                    }
                    10 => {
                        if handle.desired & 4 == 0 {
                            return Err(DENIED);
                        }
                        let replace = data.u8()? != 0;
                        if data.u8()? != 0 || handle.path == "." {
                            return Err(DENIED);
                        }
                        let size = data.u32()? as usize;
                        let path = remote_path(data.take(size)?)?;
                        if path == "." {
                            return Err(DENIED);
                        }
                        platform::rename(root, handle, &path, replace)?;
                        handle.path = path;
                    }
                    _ => return Err(NOT_SUPPORTED),
                }
                Ok((length as u32).to_le_bytes().to_vec())
            }
            9 => {
                handle.file.sync_all().map_err(status)?;
                Ok(vec![0; 4])
            }
            12 if request.minor == 1 && !handle.list_directory => Err(DENIED),
            12 if request.minor == 1 => {
                let handle = self.handles.get_mut(&request.file_id).ok_or(INVALID)?;
                let class = r.u32()?;
                let initial = r.u8()? != 0;
                let length = r.u32()? as usize;
                r.take(23)?;
                if initial {
                    let pattern = remote_pattern(r.take(length)?)?;
                    handle.enumeration = Some((Enumeration::new(&handle.file)?, pattern));
                }
                let Some((directory, pattern)) = &mut handle.enumeration else {
                    return Err(INVALID);
                };
                if let Some((name, meta)) = directory.next(&handle.file, pattern)? {
                    return Ok(sized(directory_info(class, &name, &meta)?));
                }
                Err(if initial { NOT_FOUND } else { NO_MORE })
            }
            12 | 14 | 17 => Err(NOT_SUPPORTED),
            10 => {
                let class = r.u32()?;
                let mut out = Vec::new();
                match class {
                    1 => {
                        out.extend_from_slice(&0u64.to_le_bytes());
                        out.extend_from_slice(&1u32.to_le_bytes());
                        let name = utf16(&root.folder.name);
                        out.extend_from_slice(&(name.len() as u32).to_le_bytes());
                        out.push(0);
                        out.extend(name);
                    }
                    3 | 7 => {
                        let volume = platform::volume(&root.file)?;
                        out.extend_from_slice(&volume.total.to_le_bytes());
                        out.extend_from_slice(&volume.available.to_le_bytes());
                        if class == 7 {
                            out.extend_from_slice(&volume.free.to_le_bytes());
                        }
                        out.extend_from_slice(&volume.sectors.to_le_bytes());
                        out.extend_from_slice(&volume.bytes.to_le_bytes());
                    }
                    4 => {
                        out.extend_from_slice(&7u32.to_le_bytes());
                        out.extend_from_slice(&0x20u32.to_le_bytes());
                    }
                    5 => {
                        out.extend_from_slice(
                            &(platform::VOLUME_FLAGS
                                | if root.folder.read_only { 0x00080000 } else { 0 })
                            .to_le_bytes(),
                        );
                        out.extend_from_slice(&255u32.to_le_bytes());
                        let name = utf16("RustTerm");
                        out.extend_from_slice(&(name.len() as u32).to_le_bytes());
                        out.extend(name);
                    }
                    _ => return Err(NOT_SUPPORTED),
                }
                Ok(sized(out))
            }
            _ => Err(NOT_SUPPORTED),
        }
    }
    fn create(&mut self, request: &DriveRequest, r: &mut Reader<'_>) -> IoResult<Vec<u8>> {
        // MS-RDPEFS 2.2.1.5.1 requires IDs to be reusable after close.
        let id = (1..=MAX_OPEN_FILES)
            .find(|id| !self.handles.contains_key(id))
            .ok_or(0xc000009au32)?;
        let root = self.mounts.roots.get(&request.device_id).ok_or(INVALID)?;
        let desired = r.u32()?;
        r.u64()?;
        let _attrs = r.u32()?;
        let sharing = r.u32()?;
        let disposition = r.u32()?;
        let options = r.u32()?;
        let length = r.u32()? as usize;
        let path = remote_path(r.take(length)?)?;
        r.end()?;
        // FILE_DIRECTORY_FILE permits OPEN, CREATE or OPEN_IF only, and
        // excludes FILE_NON_DIRECTORY_FILE. Validate before touching the disk.
        if disposition > 5
            || sharing & !7 != 0
            || (options & 1 != 0 && (options & 0x40 != 0 || !matches!(disposition, 1..=3)))
        {
            return Err(INVALID);
        }
        let access = u32::from(desired & (0x80000000 | 0x10000000 | 1 | 8 | 0x80) != 0)
            | (u32::from(desired & (0x40000000 | 0x10000000 | 2 | 4 | 0x10 | 0x100) != 0) << 1)
            | (u32::from(desired & (0x10000 | 0x10000000) != 0) << 2);
        let write = access & 2 != 0;
        let delete = options & 0x1000 != 0;
        if delete && access & 4 == 0 {
            return Err(DENIED);
        }
        if root.folder.read_only && (access & 6 != 0 || disposition != 1 || delete) {
            return Err(DENIED);
        }
        if (!write && matches!(disposition, 0 | 4 | 5)) || (delete && path == ".") {
            return Err(DENIED);
        }
        let params = OpenEntry {
            path: &path,
            access,
            sharing,
            disposition,
            options,
            #[cfg(windows)]
            desired,
        };
        let file = self.open_entry(root, request, &params)?;
        self.handles.insert(
            id,
            Handle {
                file,
                path,
                device: request.device_id,
                delete,
                write,
                list_directory: desired & (0x80000000 | 0x10000000 | 1) != 0,
                desired: access,
                #[cfg(target_os = "linux")]
                sharing,
                enumeration: None,
                locks: Vec::new(),
            },
        );
        let mut result = id.to_le_bytes().to_vec();
        // DR_CREATE_RSP.Information follows CreateDisposition rather than
        // the native NT IO_STATUS_BLOCK (which can also report FILE_CREATED).
        result.push(match disposition {
            3 => 1, // FILE_OPEN_IF
            5 => 3, // FILE_OVERWRITE_IF
            _ => 0,
        });
        Ok(result)
    }
}
fn remote_path(bytes: &[u8]) -> IoResult<String> {
    let text = decode_path(bytes)?;
    let path = text.trim_start_matches(['\\', '/']);
    if path.is_empty() {
        return Ok(".".into());
    }
    if path.len() > 4096 {
        return Err(INVALID);
    }
    let parts: Vec<_> = path.split(['\\', '/']).collect();
    if parts.iter().any(|p| {
        p.is_empty()
            || *p == "."
            || *p == ".."
            || p.contains(':')
            || p.chars().any(char::is_control)
    }) {
        return Err(DENIED);
    }
    Ok(parts.join("/"))
}
fn remote_pattern(bytes: &[u8]) -> IoResult<String> {
    let text = decode_path(bytes)?;
    let pattern = text.rsplit(['\\', '/']).next().unwrap_or("*");
    if pattern.len() > 255 {
        return Err(INVALID);
    }
    Ok(if pattern == "*.*" || pattern.is_empty() {
        "*".into()
    } else {
        pattern.to_lowercase()
    })
}
fn decode_path(bytes: &[u8]) -> IoResult<String> {
    if !bytes.len().is_multiple_of(2) || bytes.len() > 8194 {
        return Err(INVALID);
    }
    let mut units: Vec<_> = bytes
        .as_chunks::<2>()
        .0
        .iter()
        .map(|b| u16::from_le_bytes(*b))
        .collect();
    if units.last() == Some(&0) {
        units.pop();
    }
    if units.contains(&0) {
        return Err(INVALID);
    }
    String::from_utf16(&units).map_err(|_| INVALID)
}
fn matches_name(pattern: &str, name: &str) -> bool {
    let pattern: Vec<_> = pattern.chars().collect();
    let name: Vec<_> = name.to_lowercase().chars().collect();
    let (mut p, mut n, mut star, mut checkpoint) = (0, 0, None, 0);
    while n < name.len() {
        if p < pattern.len() && (pattern[p] == '?' || pattern[p] == name[n]) {
            p += 1;
            n += 1;
        } else if p < pattern.len() && pattern[p] == '*' {
            star = Some(p);
            p += 1;
            checkpoint = n;
        } else if let Some(s) = star {
            checkpoint += 1;
            n = checkpoint;
            p = s + 1;
        } else {
            return false;
        }
    }
    while p < pattern.len() && pattern[p] == '*' {
        p += 1;
    }
    p == pattern.len()
}
fn basic_info(meta: &FileInfo) -> Vec<u8> {
    let mut out = Vec::with_capacity(36);
    for time in meta.times {
        out.extend_from_slice(&time.to_le_bytes());
    }
    out.extend_from_slice(&meta.attributes.to_le_bytes());
    out
}
fn standard_info(meta: &FileInfo, delete: bool) -> Vec<u8> {
    let mut out = meta.allocated.to_le_bytes().to_vec();
    out.extend_from_slice(&meta.size.to_le_bytes());
    out.extend_from_slice(&meta.links.to_le_bytes());
    out.extend_from_slice(&[u8::from(delete), u8::from(meta.attributes & 0x10 != 0)]);
    out
}
fn directory_info(class: u32, name: &str, meta: &FileInfo) -> IoResult<Vec<u8>> {
    let name = utf16(name);
    let mut out = vec![0; 8];
    if class == 12 {
        out.extend_from_slice(&(name.len() as u32).to_le_bytes());
        out.extend(name);
        return Ok(out);
    }
    if !matches!(class, 1..=3) {
        return Err(NOT_SUPPORTED);
    }
    let basic = basic_info(meta);
    out.extend_from_slice(&basic[..32]);
    out.extend_from_slice(&meta.size.to_le_bytes());
    out.extend_from_slice(&meta.allocated.to_le_bytes());
    out.extend_from_slice(&basic[32..]);
    out.extend_from_slice(&(name.len() as u32).to_le_bytes());
    if class >= 2 {
        out.extend_from_slice(&0u32.to_le_bytes());
    }
    if class == 3 {
        out.extend_from_slice(&[0; 25]);
    }
    out.extend(name);
    Ok(out)
}
fn utf16(text: &str) -> Vec<u8> {
    text.encode_utf16().flat_map(u16::to_le_bytes).collect()
}
fn sized(data: Vec<u8>) -> Vec<u8> {
    let mut out = (data.len() as u32).to_le_bytes().to_vec();
    out.extend(data);
    out
}
fn error_body(request: &DriveRequest) -> Vec<u8> {
    // MS-RDPEFS 2.2.3.4.7 and 2.2.3.4.9 echo Length even for failed SETs.
    if matches!(request.major, 6 | 11)
        && let Some(length) = request.data.get(4..8)
    {
        return length.to_vec();
    }
    vec![
        0;
        if matches!(request.major, 0 | 2 | 4 | 17) {
            5
        } else {
            4
        }
    ]
}
struct Reader<'a> {
    data: &'a [u8],
}
impl<'a> Reader<'a> {
    fn new(data: &'a [u8]) -> Self {
        Self { data }
    }
    fn take(&mut self, n: usize) -> IoResult<&'a [u8]> {
        if n > self.data.len() {
            return Err(INVALID);
        }
        let (a, b) = self.data.split_at(n);
        self.data = b;
        Ok(a)
    }
    fn u8(&mut self) -> IoResult<u8> {
        Ok(self.take(1)?[0])
    }
    fn u32(&mut self) -> IoResult<u32> {
        Ok(u32::from_le_bytes(
            self.take(4)?.try_into().map_err(|_| INVALID)?,
        ))
    }
    fn u64(&mut self) -> IoResult<u64> {
        Ok(u64::from_le_bytes(
            self.take(8)?.try_into().map_err(|_| INVALID)?,
        ))
    }
    fn end(&self) -> IoResult<()> {
        if self.data.is_empty() {
            Ok(())
        } else {
            Err(INVALID)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn all_protocol_accepted_requests_fit_including_closes_in_order() {
        let (requests, mut received) = mpsc::channel(MAX_PENDING_REQUESTS);
        let (_completed, completions) = mpsc::channel(64);
        let drives = SharedDrives {
            requests,
            completions,
            mounts: watch::channel(Mounts::default()).0,
        };
        let request = |id: u32| DriveRequest {
            generation: 1,
            device_id: 1,
            file_id: id / 4,
            completion_id: id,
            major: [0, 3, 4, 2][id as usize % 4],
            minor: 0,
            data: Vec::new(),
        };
        for id in 0..256 {
            drives.request(request(id)).unwrap();
        }
        assert_eq!(
            drives.request(request(256)),
            Err(RdpError::Limit("drive request queue"))
        );
        for id in 0..256 {
            assert_eq!(received.try_recv().unwrap(), request(id));
        }
        drives.request(request(256)).unwrap();
        assert_eq!(received.try_recv().unwrap(), request(256));
        drop(received);
        assert_eq!(drives.request(request(257)), Err(RdpError::FileUnavailable));
    }

    #[test]
    fn paths_cannot_escape_an_explicit_share() {
        assert_eq!(
            remote_path(&utf16("\\folder\\file.txt")).unwrap(),
            "folder/file.txt"
        );
        for path in [
            "\\..\\outside",
            "C:\\secret",
            "\\folder\\..\\secret",
            "\\file:stream",
            "\\a\\\\b",
        ] {
            assert!(remote_path(&utf16(path)).is_err());
        }
    }
    #[test]
    fn enumeration_handles_windows_wildcards_without_regex_allocation() {
        assert!(matches_name("*.txt", "Report.TXT"));
        assert!(matches_name("file?.*", "file1.json"));
        assert!(!matches_name("*.txt", "txt.bin"));
    }
}

#[cfg(test)]
#[path = "shared_drives/worker_tests.rs"]
mod worker_tests;
