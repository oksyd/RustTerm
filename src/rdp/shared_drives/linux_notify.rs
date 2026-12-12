//! One nonblocking inotify queue per outstanding MS-RDPEFS notify request.
use super::*;
use rustix::fs::inotify::{self, CreateFlags, ReadFlags as Event, WatchFlags as Mask};
use std::{mem::MaybeUninit, os::fd::OwnedFd};

pub(in crate::rdp::shared_drives) struct Watch {
    fd: OwnedFd,
    paths: HashMap<i32, String>,
    subtree: bool,
    filter: u32,
}

impl Watch {
    pub(in crate::rdp::shared_drives) fn new(
        file: &File,
        subtree: bool,
        filter: u32,
    ) -> IoResult<Self> {
        let mask = mask(filter, subtree)?;
        let fd = inotify::init(CreateFlags::NONBLOCK | CreateFlags::CLOEXEC).map_err(os_status)?;
        let mut paths = HashMap::new();
        // Resolve every child relative to the original directory, never a symlink.
        let mut pending = vec![String::new()];
        while let Some(path) = pending.pop() {
            let dir = open(
                file,
                if path.is_empty() { "." } else { &path },
                OFlags::DIRECTORY | OFlags::RDONLY,
            )?;
            let proc = format!("/proc/self/fd/{}", dir.as_raw_fd());
            let id = inotify::add_watch(&fd, proc.as_str(), mask).map_err(os_status)?;
            if paths.contains_key(&id) {
                continue;
            }
            if subtree {
                for entry in std::fs::read_dir(proc).map_err(status)? {
                    let entry = entry.map_err(status)?;
                    if !entry.file_type().map_err(status)?.is_dir() {
                        continue;
                    }
                    let Some(name) = entry
                        .file_name()
                        .to_str()
                        .filter(|n| visible(n))
                        .map(str::to_owned)
                    else {
                        continue;
                    };
                    if paths.len() + pending.len() >= 1023 {
                        return Err(0xc000009a); // STATUS_INSUFFICIENT_RESOURCES
                    }
                    pending.push(if path.is_empty() {
                        name
                    } else {
                        format!("{path}/{name}")
                    });
                }
            }
            paths.insert(id, path.replace('/', "\\"));
        }
        Ok(Self {
            fd,
            paths,
            subtree,
            filter,
        })
    }

    pub(in crate::rdp::shared_drives) fn poll(&mut self) -> Option<IoResult<Vec<u8>>> {
        self.read().transpose()
    }

    fn read(&self) -> IoResult<Option<Vec<u8>>> {
        let mut buffer = [MaybeUninit::uninit(); 16384];
        let mut reader = inotify::Reader::new(&self.fd, &mut buffer);
        let mut out = Vec::new();
        let mut last = None;
        let mut moved = HashMap::new();
        let mut first = true;
        while first || !reader.is_buffer_empty() {
            first = false;
            let event = match reader.next() {
                Ok(event) => event,
                Err(rustix::io::Errno::AGAIN) => break,
                Err(error) => return Err(os_status(error)),
            };
            let flags = event.events();
            if flags.intersects(
                Event::QUEUE_OVERFLOW
                    | Event::IGNORED
                    | Event::UNMOUNT
                    | Event::DELETE_SELF
                    | Event::MOVE_SELF,
            ) {
                return Err(NOTIFY_ENUM_DIR);
            }
            let dir = flags.contains(Event::ISDIR);
            // Topology has changed; a fresh enumeration closes any race between
            // adding a child directory and installing watches on its contents.
            if dir
                && self.subtree
                && flags
                    .intersects(Event::CREATE | Event::DELETE | Event::MOVED_FROM | Event::MOVED_TO)
            {
                return Err(NOTIFY_ENUM_DIR);
            }
            let Some(name) = event
                .file_name()
                .and_then(|name| name.to_str().ok())
                .filter(|name| visible(name))
            else {
                continue;
            };
            let Some(action) = self.action(flags, dir) else {
                continue;
            };
            let parent = self.paths.get(&event.wd()).ok_or(NOTIFY_ENUM_DIR)?;
            let name = if parent.is_empty() {
                name.to_owned()
            } else {
                format!("{parent}\\{name}")
            };
            if out.len() + 16 + name.len() * 2 > 65536 {
                return Err(NOTIFY_ENUM_DIR);
            }
            let offset = out.len().next_multiple_of(4);
            if let Some(previous) = last {
                out[previous..previous + 4]
                    .copy_from_slice(&((offset - previous) as u32).to_le_bytes());
            }
            last = Some(offset);
            out.resize(offset, 0);
            out.extend_from_slice(&0u32.to_le_bytes());
            // A move crossing the monitored boundary has only one half.
            let action = if flags.contains(Event::MOVED_TO)
                && let Some(old) = moved.remove(&event.cookie())
            {
                out[old..old + 4].copy_from_slice(&4u32.to_le_bytes());
                5
            } else {
                if flags.contains(Event::MOVED_FROM) {
                    moved.insert(event.cookie(), out.len());
                }
                action
            };
            out.extend_from_slice(&action.to_le_bytes());
            let name = utf16(&name);
            out.extend_from_slice(&(name.len() as u32).to_le_bytes());
            out.extend(name);
        }
        if !out.is_empty() && rustix::io::ioctl_fionread(&self.fd).map_err(os_status)? != 0 {
            return Err(NOTIFY_ENUM_DIR);
        }
        Ok((!out.is_empty()).then_some(out))
    }

    fn action(&self, flags: Event, dir: bool) -> Option<u32> {
        let names = if dir { 2 } else { 1 };
        if flags.intersects(Event::CREATE | Event::MOVED_TO) {
            (self.filter & (names | 0x40) != 0).then_some(1)
        } else if flags.intersects(Event::DELETE | Event::MOVED_FROM) {
            (self.filter & names != 0).then_some(2)
        } else {
            Some(3)
        }
    }
}

fn visible(name: &str) -> bool {
    !name.contains([':', '\\']) && !name.chars().any(char::is_control)
}

fn mask(filter: u32, subtree: bool) -> IoResult<Mask> {
    if filter & 0x1ff == 0 {
        return Err(NOT_SUPPORTED);
    }
    let mut mask = Mask::ONLYDIR | Mask::DELETE_SELF | Mask::MOVE_SELF | Mask::EXCL_UNLINK;
    if subtree || filter & 3 != 0 {
        mask |= Mask::CREATE | Mask::DELETE | Mask::MOVE;
    }
    if filter & 0x40 != 0 {
        mask |= Mask::CREATE;
    }
    if filter & (4 | 0x80 | 0x100) != 0 {
        mask |= Mask::ATTRIB;
    }
    if filter & (8 | 0x10) != 0 {
        mask |= Mask::MODIFY;
    }
    if filter & 0x20 != 0 {
        mask |= Mask::ACCESS;
    }
    Ok(mask)
}
