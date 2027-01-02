use super::devices::exclusive_file_id;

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

// MS-RDPESP 3.2.5.1.7 and .10. A port returns zero Information on
// create, regardless of CreateDisposition, and a padding byte on write.
fn padded(n: u32) -> Vec<u8> {
    let mut response = n.to_le_bytes().to_vec();
    response.push(0);
    response
}

impl Serial {
    pub(super) fn handle(&mut self, req: &DriveRequest) -> DriveCompletion {
        req.complete(self.dispatch(req))
    }

    fn create(&mut self, req: &DriveRequest, header: &[u8], path: &[u8]) -> Result<Vec<u8>> {
        if !path.is_empty() || word(header, 28)? != 0 {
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
        self.open(req.generation)?;
        Ok(padded(exclusive_file_id(req)))
    }

    fn dispatch(&mut self, req: &DriveRequest) -> Result<Vec<u8>> {
        let (header, payload) = req.data.split_first_chunk::<32>().ok_or(INVALID)?;
        if req.major == 0 {
            return self.create(req, header, payload);
        }
        let port = self
            .active
            .as_mut()
            .filter(|p| req.generation == p.generation && req.file_id == exclusive_file_id(req))
            .ok_or(INVALID_HANDLE)?;
        match req.major {
            2 if payload.is_empty() => {
                self.active = None;
                Ok(vec![0; 4])
            }
            2 => Err(INVALID),
            3 | 4 => port.transfer(req.major, word(header, 0)? as usize, payload),
            14 => port.control_request(header, payload),
            _ => Err(NOT_SUPPORTED),
        }
    }
}

impl Port {
    // MS-RDPESP 3.2.5.1.4–5. Serial I/O ignores the file offset.
    fn transfer(&mut self, major: u32, length: usize, payload: &[u8]) -> Result<Vec<u8>> {
        if length > LIMIT {
            return Err(INVALID);
        }
        match major {
            3 if payload.is_empty() => self.read(length),
            4 if length == payload.len() => self.write(payload).map(padded),
            _ => Err(INVALID),
        }
    }

    fn control_request(&mut self, header: &[u8], input: &[u8]) -> Result<Vec<u8>> {
        let capacity = word(header, 0)? as usize;
        if word(header, 4)? as usize != input.len() {
            return Err(INVALID);
        }
        let bytes = self.control(word(header, 8)?, input)?;
        if bytes.len() > capacity {
            return Err(SMALL_BUFFER);
        }
        let mut response = (bytes.len() as u32).to_le_bytes().to_vec();
        response.extend(bytes);
        Ok(response)
    }
}
