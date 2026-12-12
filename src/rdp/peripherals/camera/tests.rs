use super::*;

#[test]
fn duplicate_hardware_ids_cannot_be_picked_and_duplicate_names_remain_distinct() {
    let device = |id: &str| (id.to_owned(), "Webcam".to_owned());
    let choices = choices(vec![
        device("front"),
        device("ambiguous"),
        device("rear"),
        device("ambiguous"),
    ]);
    assert_eq!(
        choices,
        vec![
            device("front"),
            ("rear".to_owned(), "Webcam (2)".to_owned())
        ]
    );
}

fn camera(id: &str, generation: Option<u64>) -> Device {
    Device {
        id: id.to_owned(),
        generation,
    }
}

#[test]
fn selected_camera_never_falls_back_to_the_first_camera() {
    let available = vec![(camera("front", Some(1)), 1), (camera("rear", Some(2)), 2)];
    assert_eq!(select(available.clone(), None).unwrap().1, 1);
    let (rear, _) = select(available.clone(), Some("rear")).unwrap();
    assert_eq!(select(available, Some("missing")), None);
    assert_eq!(rear.reopen([(camera("rear", Some(2)), 3)]), Some(3));
    assert_eq!(rear.reopen([(camera("front", Some(2)), 2)]), None);
    assert_eq!(
        rear.reopen([(camera("rear", Some(2)), 2), (camera("rear", Some(3)), 3)]),
        None
    );
}

#[test]
fn unplugged_camera_cannot_be_replaced_by_another_instance_at_the_same_path() {
    let selected = camera("same-path", Some(42));
    assert_eq!(selected.reopen([(camera("same-path", Some(43)), 8)]), None);
    assert_eq!(selected.reopen([(camera("same-path", None), 8)]), None);
    assert_eq!(selected.reopen(Vec::<(Device, u8)>::new()), None);
    let virtual_camera = camera("virtual", None);
    assert_eq!(
        virtual_camera.reopen([(camera("virtual", None), 5)]),
        Some(5)
    );
}

#[test]
fn token_is_stable_and_does_not_disclose_an_os_device_path() {
    let token = device_id(b"camera-serial");
    assert_eq!(token, device_id(b"camera-serial"));
    assert_ne!(token, device_id(b"other-camera"));
    assert_eq!(token.len(), 64);
    assert!(
        token
            .bytes()
            .all(|c| c.is_ascii_hexdigit() && !c.is_ascii_uppercase())
    );
}

#[test]
fn samples_match_the_negotiated_resolution_and_format() {
    let yuy2 = MediaType::new(VideoFormat::Yuy2, (1280, 720), (30, 1)).unwrap();
    let jpeg = MediaType::new(VideoFormat::Mjpeg, (1280, 720), (30, 1)).unwrap();
    assert!(valid_sample(yuy2, &vec![0; 1280 * 720 * 2]));
    assert!(!valid_sample(yuy2, &vec![0; 640 * 480 * 2]));
    assert!(!valid_sample(jpeg, &[0, 1, 2]));
    assert!(!valid_sample(jpeg, &[]));
    assert!(valid_sample(jpeg, &[0xff, 0xd8, 0xff, 0xd9]));
}

#[test]
fn one_dropped_sample_can_recover_but_device_failure_never_blocks_on_a_retry() {
    let mode = MediaType::new(VideoFormat::Yuy2, (2, 1), (30, 1)).unwrap();
    let mut frames = [
        Some(vec![]),
        Some(vec![1, 2, 3, 4]),
        None,
        Some(vec![4, 3, 2, 1]),
    ]
    .into_iter();
    let mut read = || frames.next().unwrap();
    assert_eq!(sample(mode, &mut read), vec![1, 18, 0, 1, 2, 3, 4]);
    assert_eq!(sample(mode, &mut read), vec![1, 19, 0, 1, 0, 0, 0]);
    assert_eq!(sample(mode, &mut read), vec![1, 18, 0, 4, 3, 2, 1]);
    let mut count = 0;
    assert_eq!(
        sample(mode, || {
            count += 1;
            Some(vec![9])
        }),
        vec![1, 19, 0, 1, 0, 0, 0]
    );
    assert_eq!(count, 2);
}

#[test]
fn advertised_modes_are_bounded_and_deduplicated_with_a_native_default() {
    let hd = MediaType::new(VideoFormat::Mjpeg, (1280, 720), (30, 1)).unwrap();
    let vga = MediaType::new(VideoFormat::Yuy2, (640, 480), (30, 1)).unwrap();
    let fractional = MediaType::new(VideoFormat::Mjpeg, (1920, 1080), (30_000, 1001)).unwrap();
    let excessive = MediaType::new(VideoFormat::Mjpeg, (100_000, 100_000), (30, 1)).unwrap();
    assert_eq!(
        modes(vec![vga, hd, fractional, hd, excessive]),
        vec![hd, fractional, vga]
    );
}
