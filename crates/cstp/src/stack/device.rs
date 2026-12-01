//! A point-to-point IP device backed by the authenticated CSTP connection.
use smoltcp::{
    phy::{self, DeviceCapabilities, Medium},
    time::Instant,
};
use tokio::sync::mpsc;

pub(super) type Frame = (u8, Vec<u8>);

pub(super) struct Device {
    pub incoming: Option<Vec<u8>>,
    pub tx: mpsc::Sender<Frame>,
    pub mtu: usize,
    pub last_send: tokio::time::Instant,
}

pub(super) struct Rx(Vec<u8>);
pub(super) struct Tx<'a>(mpsc::Permit<'a, Frame>, &'a mut tokio::time::Instant);

impl phy::RxToken for Rx {
    fn consume<R, F>(self, f: F) -> R
    where
        F: FnOnce(&[u8]) -> R,
    {
        f(&self.0)
    }
}
impl phy::TxToken for Tx<'_> {
    fn consume<R, F>(self, len: usize, f: F) -> R
    where
        F: FnOnce(&mut [u8]) -> R,
    {
        let mut packet = vec![0; len];
        let result = f(&mut packet);
        self.0.send((0, packet));
        *self.1 = tokio::time::Instant::now();
        result
    }
}

impl phy::Device for Device {
    type RxToken<'a> = Rx;
    type TxToken<'a> = Tx<'a>;
    fn receive(&mut self, _: Instant) -> Option<(Rx, Tx<'_>)> {
        self.incoming.as_ref()?;
        let permit = self.tx.try_reserve().ok()?;
        Some((Rx(self.incoming.take()?), Tx(permit, &mut self.last_send)))
    }
    fn transmit(&mut self, _: Instant) -> Option<Tx<'_>> {
        Some(Tx(self.tx.try_reserve().ok()?, &mut self.last_send))
    }
    fn capabilities(&self) -> DeviceCapabilities {
        let mut caps = DeviceCapabilities::default();
        caps.medium = Medium::Ip;
        caps.max_transmission_unit = self.mtu;
        caps
    }
}
