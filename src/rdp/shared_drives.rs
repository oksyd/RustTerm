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
const INFO_LENGTH_MISMATCH: u32 = 0xc0000004;
const INVALID: u32 = 0xc000000d;
const NOT_SUPPORTED: u32 = 0xc00000bb;
const NOT_FOUND: u32 = 0xc000000f;
const END_OF_FILE: u32 = 0xc0000011;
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
// MS-RDPEFS 2.2.1.4.1 uses the MS-SMB2 access mask, not FILE_SHARE_*.
// Map generic requests once and keep only rights used by this worker.
#[derive(Clone, Copy)]
struct Access(u32);

impl Access {
    const READ_DATA: u32 = 1; // FILE_LIST_DIRECTORY for directory handles
    const WRITE_DATA: u32 = 2;
    const APPEND_DATA: u32 = 4;
    const WRITE_EA: u32 = 0x10;
    const EXECUTE: u32 = 0x20;
    const WRITE_ATTRIBUTES: u32 = 0x100;
    const DELETE: u32 = 0x10000;
    const WRITE: u32 = Self::WRITE_DATA | Self::APPEND_DATA;
    const MODIFY: u32 = Self::WRITE | Self::WRITE_EA | Self::WRITE_ATTRIBUTES | Self::DELETE;

    fn new(desired: u32) -> Self {
        let mut rights = desired & (Self::READ_DATA | Self::EXECUTE | Self::MODIFY);
        for (generic, bits) in [
            (0x80000000, Self::READ_DATA),
            (
                0x40000000,
                Self::WRITE | Self::WRITE_EA | Self::WRITE_ATTRIBUTES,
            ),
            (0x20000000, Self::EXECUTE),
            (0x10000000, Self::READ_DATA | Self::EXECUTE | Self::MODIFY),
        ] {
            if desired & generic != 0 {
                rights |= bits;
            }
        }
        Self(rights)
    }

    fn any(self, mask: u32) -> bool {
        self.0 & mask != 0
    }

    fn append_only(self) -> bool {
        self.0 & Self::WRITE == Self::APPEND_DATA
    }
}

struct Handle {
    file: File,
    path: String,
    device: u32,
    delete: bool,
    access: Access,
    #[cfg(target_os = "linux")]
    sharing: u32,
    locks: Vec<(DriveRange, bool)>,
    enumeration: Option<(Enumeration, String)>,
}
struct OpenEntry<'a> {
    path: &'a str,
    access: Access,
    sharing: u32,
    disposition: u32,
    options: u32,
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

impl Pending {
    fn poll(
        &mut self,
        handles: &mut HashMap<u32, Handle>,
        request: &DriveRequest,
        close: Option<(u32, u32)>,
        locked: &AtomicBool,
    ) -> Option<IoResult<Vec<u8>>> {
        if let Some(id) = close {
            return (id == (request.device_id, request.file_id)).then_some(Err(0xc0000120));
        }
        if locked.load(Ordering::Acquire) {
            return Some(Err(DENIED));
        }
        match self {
            Self::Watch(watch) => watch.poll().map(|result| result.map(sized)),
            Self::Lock(lock) => match locks::apply(handles, request, lock) {
                Err(locks::BUSY) => None,
                result => Some(result.map(|()| vec![0; 5])),
            },
        }
    }
}

struct Worker {
    mounts: Mounts,
    handles: HashMap<u32, Handle>,
    pending: Vec<(DriveRequest, Pending)>,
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
                    if tx.send(request.complete(result)).await.is_err() { break; }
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
        if !handle.access.any(Access::READ_DATA)
            || !handle.file.metadata().map_err(status)?.is_dir()
        {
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
            let Some(result) = pending.poll(&mut self.handles, request, close, locked) else {
                index += 1;
                continue;
            };
            let data = if result.is_ok() && locked.load(Ordering::Acquire) {
                Err(DENIED)
            } else {
                result
            };
            let response = request.complete(data);
            self.pending.remove(index);
            if tx.send(response).await.is_err() {
                break;
            }
        }
    }

    fn process(&mut self, request: &DriveRequest) -> IoResult<Vec<u8>> {
        let mut r = Reader::new(&request.data);
        if request.major == 0 {
            return self.create(request, &mut r);
        }
        let root = self.mounts.roots.get(&request.device_id).ok_or(INVALID)?;
        let handle = self
            .handles
            .get(&request.file_id)
            .filter(|h| h.device == request.device_id)
            .ok_or(0xc0000008u32)?;
        match request.major {
            2 => self
                .handles
                .remove(&request.file_id)
                .ok_or(INVALID)?
                .close(root),
            3 | 4 => self.transfer(root, handle, request.major == 4, r),
            5 => handle.query_information(r.u32()?),
            6 => self
                .handles
                .get_mut(&request.file_id)
                .ok_or(INVALID)?
                .set_information(root, r),
            9 => {
                handle.file.sync_all().map_err(status)?;
                Ok(vec![0; 4])
            }
            10 => root.query_volume(r.u32()?),
            12 => self
                .handles
                .get_mut(&request.file_id)
                .ok_or(INVALID)?
                .query_directory(request.minor, r),
            _ => Err(NOT_SUPPORTED),
        }
    }

    fn transfer(
        &self,
        root: &Root,
        handle: &Handle,
        write: bool,
        mut r: Reader<'_>,
    ) -> IoResult<Vec<u8>> {
        if write && root.folder.read_only {
            return Err(DENIED);
        }
        handle.require(if write {
            Access::WRITE
        } else {
            Access::READ_DATA
        })?;
        let length = r.u32()? as usize;
        let offset = r.u64()?;
        r.take(20)?;
        if length > MAX_IO {
            return Err(INVALID);
        }
        if !write {
            self.check_io(handle, offset, length, false)?;
            let mut data = vec![0; length];
            let n = platform::read_at(&handle.file, &mut data, offset).map_err(status)?;
            // MS-RDPEFS 2.2.3.4.3 and MS-FSA 2.1.5.3 distinguish a
            // short successful read from an attempt to read past EOF.
            if n == 0 && length != 0 {
                return Err(END_OF_FILE);
            }
            data.truncate(n);
            return Ok(sized(data));
        }
        let data = r.take(length)?;
        r.end()?;
        if handle.access.append_only() {
            // Check locks at EOF. The OS append handle also prevents
            // overwrites if another writer extends the file meanwhile.
            let end = handle.file.metadata().map_err(status)?.len();
            self.check_io(handle, end, length, true)?;
            std::io::Write::write_all(&mut &handle.file, data).map_err(status)?;
        } else {
            self.check_io(handle, offset, length, true)?;
            platform::write_at(&handle.file, data, offset).map_err(status)?;
        }
        let mut reply = (length as u32).to_le_bytes().to_vec();
        reply.push(0);
        Ok(reply)
    }

    fn create(&mut self, request: &DriveRequest, r: &mut Reader<'_>) -> IoResult<Vec<u8>> {
        // MS-RDPEFS 2.2.1.5.1 requires IDs to be reusable after close.
        let id = (1..=MAX_OPEN_FILES)
            .find(|id| !self.handles.contains_key(id))
            .ok_or(0xc000009au32)?;
        let root = self.mounts.roots.get(&request.device_id).ok_or(INVALID)?;
        let access = Access::new(r.u32()?);
        r.u64()?;
        let _attrs = r.u32()?;
        let sharing = r.u32()?;
        let disposition = r.u32()?;
        let options = r.u32()?;
        let length = r.u32()? as usize;
        let path = remote_path(r.take(length)?)?;
        r.end()?;
        let params = OpenEntry {
            path: &path,
            access,
            sharing,
            disposition,
            options,
        };
        params.validate()?;
        let delete = options & 0x1000 != 0;
        params.check_access(root, delete)?;
        let file = self.open_entry(root, request, &params)?;
        self.handles.insert(
            id,
            Handle {
                file,
                path,
                device: request.device_id,
                delete,
                access,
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

impl OpenEntry<'_> {
    fn validate(&self) -> IoResult<()> {
        let Self {
            disposition,
            sharing,
            options,
            ..
        } = *self;
        // FILE_DIRECTORY_FILE permits OPEN, CREATE or OPEN_IF only, and
        // excludes FILE_NON_DIRECTORY_FILE. Validate before touching the disk.
        if disposition > 5
            || sharing & !7 != 0
            || (options & 1 != 0 && (options & 0x40 != 0 || !matches!(disposition, 1..=3)))
        {
            return Err(INVALID);
        }
        Ok(())
    }

    fn check_access(&self, root: &Root, delete: bool) -> IoResult<()> {
        let Self {
            disposition,
            path,
            access,
            ..
        } = *self;
        if delete && (!access.any(Access::DELETE) || path == ".") {
            return Err(DENIED);
        }
        if root.folder.read_only && (access.any(Access::MODIFY) || disposition != 1) {
            return Err(DENIED);
        }
        if !access.any(Access::WRITE_DATA) && matches!(disposition, 0 | 4 | 5) {
            return Err(DENIED);
        }
        Ok(())
    }
}

impl Handle {
    fn require(&self, mask: u32) -> IoResult<()> {
        self.access.any(mask).then_some(()).ok_or(DENIED)
    }

    fn close(self, root: &Root) -> IoResult<Vec<u8>> {
        if self.delete {
            platform::remove(root, &self)?;
        }
        Ok(vec![0; 5])
    }

    fn query_information(&self, class: u32) -> IoResult<Vec<u8>> {
        let meta = platform::metadata(&self.file)?;
        let data = match class {
            4 => basic_info(&meta),
            5 => standard_info(&meta, self.delete),
            35 => {
                let mut b = meta.attributes.to_le_bytes().to_vec();
                b.extend_from_slice(&0u32.to_le_bytes());
                b
            }
            _ => return Err(NOT_SUPPORTED),
        };
        Ok(sized(data))
    }

    fn set_information(&mut self, root: &Root, mut r: Reader<'_>) -> IoResult<Vec<u8>> {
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
                self.require(Access::WRITE_ATTRIBUTES)?;
                let times = [data.u64()?, data.u64()?, data.u64()?, data.u64()?];
                platform::set_basic(&self.file, times, data.u32()?)?;
            }
            13 => {
                self.require(Access::DELETE)?;
                // MS-RDPEFS 2.2.3.3.9 implies DeletePending for an empty buffer.
                let delete = length == 0 || data.u8()? != 0;
                if delete && self.path == "." {
                    return Err(DENIED);
                }
                self.delete = delete;
            }
            19 | 20 => self.set_size(class, data)?,
            10 => self.rename(root, data)?,
            _ => return Err(NOT_SUPPORTED),
        }
        Ok((length as u32).to_le_bytes().to_vec())
    }

    fn set_size(&self, class: u32, mut data: Reader<'_>) -> IoResult<()> {
        // MS-FSA 2.1.5.15.1 and 2.1.5.15.5 validate size and object type first.
        let size = data.u64().map_err(|_| INFO_LENGTH_MISMATCH)?;
        let metadata = self.file.metadata().map_err(status)?;
        if metadata.is_dir() || size > i64::MAX as u64 {
            return Err(INVALID);
        }
        self.require(Access::WRITE_DATA)?;
        if class == 20 || size < metadata.len() {
            self.file.set_len(size).map_err(status)?;
        }
        Ok(())
    }

    fn rename(&mut self, root: &Root, mut data: Reader<'_>) -> IoResult<()> {
        self.require(Access::DELETE)?;
        let replace = data.u8()? != 0;
        if data.u8()? != 0 || self.path == "." {
            return Err(DENIED);
        }
        let size = data.u32()? as usize;
        let path = remote_path(data.take(size)?)?;
        if path == "." {
            return Err(DENIED);
        }
        platform::rename(root, self, &path, replace)?;
        self.path = path;
        Ok(())
    }

    fn query_directory(&mut self, minor: u32, mut r: Reader<'_>) -> IoResult<Vec<u8>> {
        if minor != 1 {
            return Err(NOT_SUPPORTED);
        }
        self.require(Access::READ_DATA)?;
        let class = r.u32()?;
        let initial = r.u8()? != 0;
        let length = r.u32()? as usize;
        r.take(23)?;
        if initial {
            let pattern = remote_pattern(r.take(length)?)?;
            self.enumeration = Some((Enumeration::new(&self.file)?, pattern));
        }
        let Some((directory, pattern)) = &mut self.enumeration else {
            return Err(INVALID);
        };
        if let Some((name, meta)) = directory.next(&self.file, pattern)? {
            return Ok(sized(directory_info(class, &name, &meta)?));
        }
        Err(if initial { NOT_FOUND } else { NO_MORE })
    }
}

impl Root {
    fn query_volume(&self, class: u32) -> IoResult<Vec<u8>> {
        let mut out = Vec::new();
        match class {
            1 => {
                out.extend_from_slice(&0u64.to_le_bytes());
                out.extend_from_slice(&1u32.to_le_bytes());
                let name = utf16(&self.folder.name);
                out.extend_from_slice(&(name.len() as u32).to_le_bytes());
                out.push(0);
                out.extend(name);
            }
            3 | 7 => {
                let volume = platform::volume(&self.file)?;
                out.extend_from_slice(&volume.total.to_le_bytes());
                out.extend_from_slice(&volume.available.to_le_bytes());
                if class == 7 {
                    out.extend_from_slice(&volume.free.to_le_bytes());
                }
                out.extend_from_slice(&volume.sectors.to_le_bytes());
                out.extend_from_slice(&volume.bytes.to_le_bytes());
            }
            4 => {
                // MS-FSCC 2.5.10: FILE_DEVICE_IS_MOUNTED and FILE_READ_ONLY_DEVICE.
                let characteristics: u32 = 0x20 | if self.folder.read_only { 2 } else { 0 };
                out.extend_from_slice(&7u32.to_le_bytes());
                out.extend_from_slice(&characteristics.to_le_bytes());
            }
            5 => {
                out.extend_from_slice(
                    &(platform::VOLUME_FLAGS | if self.folder.read_only { 0x00080000 } else { 0 })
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
    // MS-RDPEFS 3.2.5.2.3 reserves these device names on every host.
    // Apply the same rule to rename targets so the new path remains openable.
    if path.eq_ignore_ascii_case("CLOCK$") || crate::windows_filename::is_device_name(path) {
        return Err(DENIED);
    }
    let parts: Vec<_> = path.split(['\\', '/']).collect();
    if parts.iter().any(|p| {
        matches!(*p, "" | "." | "..") || p.contains(':') || p.chars().any(char::is_control)
    }) {
        return Err(DENIED);
    }
    Ok(parts.join("/"))
}
fn remote_pattern(bytes: &[u8]) -> IoResult<String> {
    let text = decode_path(bytes)?;
    let pattern = text.rsplit(['\\', '/']).next().unwrap_or("*");
    if pattern.encode_utf16().count() > 255 {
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
// MS-FSA 2.1.4.4. Windows can send translated DOS wildcard characters
// in a directory search. Match UTF-16 code units, including surrogate pairs.
fn matches_name(pattern: &str, name: &str) -> bool {
    if pattern == "*" {
        return true;
    }
    let name = name.to_lowercase();
    let suffix = pattern.strip_prefix('*').unwrap_or(pattern);
    if !suffix.contains(['*', '?', '<', '>', '"']) {
        return if pattern == suffix {
            name == pattern
        } else {
            name.ends_with(suffix)
        };
    }

    matches_expression(pattern, &name)
}

fn matches_expression(pattern: &str, name: &str) -> bool {
    const STAR: u16 = b'*' as u16;
    const DOS_STAR: u16 = b'<' as u16;
    let name: Vec<_> = name.encode_utf16().collect();
    let pattern: Vec<_> = pattern.encode_utf16().collect();
    let last_dot = name.iter().rposition(|&unit| unit == u16::from(b'.'));
    // matched[i] tracks whether the remaining expression matches name[i..].
    // One extra false entry prevents a star consuming past the end.
    let mut matched = vec![false; name.len() + 2];
    matched[name.len()] = true;
    for token in pattern.into_iter().rev() {
        let mut consume = false;
        for i in (0..=name.len()).rev() {
            let rest = matched[i];
            matched[i] = match token {
                STAR => rest || matched[i + 1],
                DOS_STAR => rest || (last_dot != Some(i) && matched[i + 1]),
                _ => match_unit(token, name.get(i).copied(), rest, consume),
            };
            consume = rest;
        }
    }
    matched[0]
}

fn match_unit(token: u16, unit: Option<u16>, skip: bool, consume: bool) -> bool {
    const QUESTION: u16 = b'?' as u16;
    const DOT: u16 = b'.' as u16;
    const DOS_QM: u16 = b'>' as u16;
    const DOS_DOT: u16 = b'"' as u16;

    match (token, unit) {
        (DOS_QM, None | Some(DOT)) | (DOS_DOT, None) => skip,
        (QUESTION | DOS_QM, _) | (DOS_DOT, Some(DOT)) => consume,
        (DOS_DOT, _) => false,
        _ => unit == Some(token) && consume,
    }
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
