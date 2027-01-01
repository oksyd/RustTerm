type Result<T> = std::result::Result<T, u32>;
const INVALID: u32 = 0xc000_000d;
const INVALID_HANDLE: u32 = 0xc000_0008;
#[cfg(target_os = "linux")]
const DENIED: u32 = 0xc000_0022;
const IO_ERROR: u32 = 0xc000_0185;
const NOT_SUPPORTED: u32 = 0xc000_00bb;
const SMALL_BUFFER: u32 = 0xc000_0023;
const BUSY: u32 = 0xc000_0043;
const LIMIT: usize = 1024 * 1024 - 4;

fn word(bytes: &[u8], offset: usize) -> Result<u32> {
    let value = bytes.get(offset..offset + 4).ok_or(INVALID)?;
    Ok(u32::from_le_bytes(value.try_into().map_err(|_| INVALID)?))
}

fn count(n: u32, extra: u8) -> Vec<u8> {
    let mut response = n.to_le_bytes().to_vec();
    response.push(extra);
    response
}

impl Serial {
    pub(super) fn handle(&mut self, req: &DriveRequest) -> DriveCompletion {
        let (status, data) = match self.dispatch(req) {
            Ok(data) => (0, data),
            Err(status) => (
                status,
                vec![0; if matches!(req.major, 0 | 4) { 5 } else { 4 }],
            ),
        };
        DriveCompletion {
            generation: req.generation,
            device_id: req.device_id,
            completion_id: req.completion_id,
            status,
            data,
        }
    }

    fn dispatch(&mut self, req: &DriveRequest) -> Result<Vec<u8>> {
        let (header, payload) = req.data.split_first_chunk::<32>().ok_or(INVALID)?;
        if req.major == 0 {
            if !payload.is_empty() || word(header, 28)? != 0 {
                return Err(INVALID);
            }
            if self
                .active
                .as_ref()
                .is_some_and(|port| port.generation == req.generation)
            {
                return Err(BUSY);
            }
            self.active = None;
            return self.open(req.generation, word(header, 20)?);
        }
        let port = self
            .active
            .as_mut()
            .filter(|p| req.generation == p.generation && req.file_id == p.handle)
            .ok_or(INVALID_HANDLE)?;
        let length = word(header, 0)? as usize;
        match req.major {
            2 if payload.is_empty() => {
                self.active = None;
                Ok(vec![0; 4])
            }
            // MS-RDPESP 3.2.5.1.4–5. Serial I/O ignores the file offset.
            3 | 4 if length > LIMIT => Err(INVALID),
            3 if payload.is_empty() => port.read(length),
            4 if length == payload.len() => port.write(payload),
            14 if word(header, 4)? as usize == payload.len() => {
                let bytes = port.control(word(header, 8)?, payload)?;
                if bytes.len() > length {
                    return Err(SMALL_BUFFER);
                }
                let mut response = (bytes.len() as u32).to_le_bytes().to_vec();
                response.extend(bytes);
                Ok(response)
            }
            2 | 3 | 4 | 14 => Err(INVALID),
            _ => Err(NOT_SUPPORTED),
        }
    }
}
