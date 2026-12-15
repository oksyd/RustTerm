//! Acquire fixes only for a negotiated, explicitly shared location channel.
use super::{Epoch, Reply};
use crate::rdp::{RdpError, RdpEvent};
use rustrdp::location::{Location, Position};
use std::time::Duration;
use tokio::sync::mpsc;

#[derive(Default)]
pub(super) struct Subscription(Option<tokio::task::JoinHandle<()>>);

impl Drop for Subscription {
    fn drop(&mut self) {
        if let Some(task) = self.0.take() {
            task.abort();
        }
    }
}

struct Stream {
    id: u32,
    epoch: Epoch,
    tx: mpsc::Sender<Reply>,
    protocol: Location,
}

impl Subscription {
    pub(super) fn receive(
        &mut self,
        id: u32,
        epoch: Epoch,
        request: &[u8],
        tx: &mpsc::Sender<Reply>,
    ) {
        if self.0.is_some() {
            return;
        }
        let mut protocol = Location::default();
        let Some(ready) = protocol.ready(request) else {
            return;
        };
        let mut stream = Stream {
            id,
            epoch,
            tx: tx.clone(),
            protocol,
        };
        self.0 = Some(tokio::spawn(async move {
            let link = stream.tx.clone();
            tokio::select! {
                _=link.closed()=>return,
                _=subscribe(&mut stream,ready)=>{}
            }
            let error = RdpError::DeviceUnavailable(crate::i18n::messages::RDP_LOCATION);
            let _ = link
                .send(Reply::UserEvent(
                    id,
                    epoch,
                    Box::new(RdpEvent::RequestRejected(error)),
                ))
                .await;
            let _ = link.send(Reply::Channel(id, epoch, None)).await;
        }));
    }
}

impl Stream {
    async fn send(&self, data: Vec<u8>) -> Option<()> {
        self.tx
            .send(Reply::Channel(self.id, self.epoch, Some(data)))
            .await
            .ok()
    }
    async fn publish(&mut self, fix: Position) -> Option<()> {
        if let Ok(Some(data)) = self.protocol.update(fix) {
            self.send(data).await?;
        }
        Some(())
    }
}

#[cfg(target_os = "linux")]
async fn subscribe(stream: &mut Stream, ready: Vec<u8>) -> Option<()> {
    use futures_util::StreamExt;
    use std::collections::HashMap;
    use zbus::{
        Proxy,
        zvariant::{OwnedObjectPath, OwnedValue, Value},
    };
    const DEST: &str = "org.freedesktop.portal.Desktop";
    const BASE: &str = "/org/freedesktop/portal/desktop";
    type Properties = HashMap<String, OwnedValue>;

    // An unshared bus connection ties portal permissions and pending requests to this task.
    let bus = zbus::Connection::session().await.ok()?;
    let portal = Proxy::new(&bus, DEST, BASE, "org.freedesktop.portal.Location")
        .await
        .ok()?;
    let token = uuid::Uuid::new_v4().simple().to_string();
    let options = HashMap::from([
        ("session_handle_token", Value::from(token.as_str())),
        ("accuracy", Value::from(4u32)),
        ("time-threshold", Value::from(5u32)),
    ]);
    let session: OwnedObjectPath = portal.call("CreateSession", &(options,)).await.ok()?;
    let guard = Proxy::new(
        &bus,
        DEST,
        session.as_str(),
        "org.freedesktop.portal.Session",
    )
    .await
    .ok()?;
    let mut closed = guard.receive_signal("Closed").await.ok()?;
    let mut updates = portal.receive_signal("LocationUpdated").await.ok()?;
    let bus_id = bus
        .unique_name()?
        .as_str()
        .strip_prefix(':')?
        .replace('.', "_");
    let request_path = format!("{BASE}/request/{bus_id}/{token}");
    let request = Proxy::new(
        &bus,
        DEST,
        request_path.as_str(),
        "org.freedesktop.portal.Request",
    )
    .await
    .ok()?;
    let mut responses = request.receive_signal("Response").await.ok()?;
    let handle: OwnedObjectPath = portal
        .call(
            "Start",
            &(
                &session,
                "",
                HashMap::from([("handle_token", Value::from(token.as_str()))]),
            ),
        )
        .await
        .ok()?;
    if handle.as_str() != request_path {
        return None;
    }
    let response = tokio::time::timeout(Duration::from_secs(120), responses.next())
        .await
        .ok()??;
    let (result, _): (u32, Properties) = response.body().deserialize().ok()?;
    if result != 0 {
        return None;
    }
    stream.send(ready).await?;
    loop {
        let msg = tokio::select! {
            _=closed.next()=>return None,
            update=updates.next()=>update?,
        };
        let (owner, props): (OwnedObjectPath, Properties) = msg.body().deserialize().ok()?;
        if owner != session {
            continue;
        }
        let number = |key: &str| f64::try_from(props.get(key)?).ok();
        if let (Some(latitude), Some(longitude)) = (number("Latitude"), number("Longitude")) {
            let altitude = number("Altitude")
                .filter(|a| a.is_finite() && *a != -f64::MAX)
                .unwrap_or_default()
                .round() as i32;
            stream
                .publish(Position {
                    latitude,
                    longitude,
                    altitude,
                    details: None,
                })
                .await?;
        }
    }
}

#[cfg(windows)]
async fn subscribe(stream: &mut Stream, ready: Vec<u8>) -> Option<()> {
    use rustrdp::location::{Details, Source};
    use windows::Devices::Geolocation::{Geolocator, PositionSource};
    let (tx, rx) = tokio::sync::oneshot::channel();
    stream
        .tx
        .send(Reply::UserEvent(
            stream.id,
            stream.epoch,
            Box::new(RdpEvent::LocationAccess(tx)),
        ))
        .await
        .ok()?;
    if !tokio::time::timeout(Duration::from_secs(120), rx)
        .await
        .ok()?
        .ok()?
    {
        return None;
    }
    let locator = Geolocator::new().ok()?;
    stream.send(ready).await?;
    loop {
        let fix = locator
            .GetGeopositionAsync()
            .ok()?
            .await
            .ok()?
            .Coordinate()
            .ok()?;
        let details = (|| {
            let source = match fix.PositionSource().ok()? {
                PositionSource::Cellular => Source::Cellular,
                PositionSource::Satellite => Source::Satellite,
                PositionSource::WiFi => Source::Wifi,
                PositionSource::IPAddress => Source::Ip,
                _ => return None,
            };
            Some(Details {
                source,
                accuracy: fix.Accuracy().ok()?,
                heading: fix.Heading().ok()?.Value().ok()?,
                speed: fix.Speed().ok()?.Value().ok()?,
            })
        })();
        let point = fix.Point().ok()?.Position().ok()?;
        let position = Position {
            latitude: point.Latitude,
            longitude: point.Longitude,
            altitude: point.Altitude.round() as i32,
            details,
        };
        stream.publish(position).await?;
        tokio::time::sleep(Duration::from_secs(5)).await;
    }
}
