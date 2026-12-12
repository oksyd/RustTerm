use super::*;
use std::cell::RefCell;

#[derive(Default)]
struct TestApi(RefCell<Vec<Native>>);
impl Backend for TestApi {
    fn establish(&self, _: u32) -> CardResult<Native> {
        Ok(3000)
    }
    fn release(&self, handle: Native) -> CardResult<()> {
        self.0.borrow_mut().push(handle);
        Ok(())
    }
    fn changes(&self, _: Native, _: &[ReaderState]) -> CardResult<Vec<ReaderEvent>> {
        Err(TIMEOUT)
    }
    fn connect(&self, _: Native, _: &str, _: u32, _: u32) -> CardResult<(Native, u32)> {
        Ok((8000, 1))
    }
    fn disposition(&self, card: Native, action: Action, _: u32) -> CardResult<()> {
        if action == Action::Disconnect {
            self.0.borrow_mut().push(card);
        }
        Ok(())
    }
}

fn request(code: u32, words: &[u32]) -> DriveRequest {
    let mut data = vec![0; 32];
    data[..4].copy_from_slice(&2048u32.to_le_bytes());
    data[8..12].copy_from_slice(&(0x90000 | code).to_le_bytes());
    data.extend([1, 16, 8, 0, 204, 204, 204, 204]);
    data.extend(((words.len() * 4).next_multiple_of(8) as u32).to_le_bytes());
    data.extend([0; 4]);
    data.extend(words.iter().flat_map(|w| w.to_le_bytes()));
    data.resize(data.len().next_multiple_of(8), 0);
    let len = (data.len() - 32) as u32;
    data[4..8].copy_from_slice(&len.to_le_bytes());
    DriveRequest {
        generation: 4,
        device_id: 0x80000020,
        file_id: 0,
        completion_id: code,
        major: 14,
        minor: 0,
        data,
    }
}
fn result(response: DriveCompletion) -> u32 {
    assert_eq!(response.status, 0);
    u32::from_le_bytes(response.data[20..24].try_into().unwrap())
}

#[test]
fn pcsc_handles_never_cross_the_wire_and_context_release_disconnects_all_cards() {
    let mut cards = SmartCard::with_api(TestApi::default());
    let reply = cards.handle(&request(20, &[2])).unwrap();
    let ctx = u32::from_le_bytes(reply.data[36..40].try_into().unwrap());
    assert_ne!(ctx, 3000);
    let reply = cards
        .handle(&request(0xb0, &[1, 4, 2, 2, 3, 2, 0, 2, 65, 4, ctx]))
        .unwrap();
    let handle = u32::from_le_bytes(reply.data[56..60].try_into().unwrap());
    assert_ne!(handle, 8000);
    let forged = request(0xb8, &[4, 1, 4, 2, 0, 4, ctx, 4, 8000]);
    assert_eq!(result(cards.handle(&forged).unwrap()), INVALID_HANDLE);
    assert_eq!(
        result(cards.handle(&request(24, &[4, 1, 4, ctx])).unwrap()),
        0
    );
    assert_eq!(*cards.api.0.borrow(), [8000, 3000]);
    assert_eq!(result(cards.handle(&forged).unwrap()), INVALID_HANDLE);
}

#[test]
fn infinite_status_wait_allows_cancel_to_complete_before_the_next_poll() {
    let mut cards = SmartCard::with_api(TestApi::default());
    let reply = cards.handle(&request(20, &[2])).unwrap();
    let ctx = u32::from_le_bytes(reply.data[36..40].try_into().unwrap());
    let wait = request(0xa4, &[4, 1, u32::MAX, 0, 0, 4, ctx]);
    assert!(cards.handle(&wait).is_none());
    assert!(cards.poll().is_empty());
    assert_eq!(
        result(cards.handle(&request(0xa8, &[4, 1, 4, ctx])).unwrap()),
        0
    );
    let mut finishes = cards.poll();
    assert_eq!(finishes.len(), 1);
    let done = finishes.remove(0);
    assert_eq!(done.completion_id, 0xa4);
    assert_eq!(result(done), CANCELLED);
    assert!(cards.poll().is_empty());
}
