use std::collections::HashMap;
use std::time::{Duration, Instant};
use wasm_abp::command::{self, Launch};

#[test]
fn command_exit_is_reported_and_compute_can_be_cancelled() {
    let root = std::env::temp_dir().join(format!("oronbox-command-{}", std::process::id()));
    std::fs::create_dir_all(&root).unwrap();
    let header = [
        0, 97, 115, 109, 1, 0, 0, 0, 1, 4, 1, 96, 0, 0, 3, 2, 1, 0, 7, 10, 1, 6, 95, 115, 116, 97,
        114, 116, 0, 0,
    ];
    for (name, body) in [
        ("exit", vec![10, 4, 1, 2, 0, 11]),
        ("loop", vec![10, 9, 1, 7, 0, 3, 64, 12, 0, 11, 11]),
    ] {
        let path = root.join(format!("{name}.wasm"));
        std::fs::write(&path, [header.to_vec(), body].concat()).unwrap();
        let handle = command::start(Launch {
            module: path.to_str().unwrap().into(),
            args: vec![],
            env: HashMap::new(),
            preopens: HashMap::new(),
            writable: vec![],
        })
        .unwrap();
        if name == "exit" {
            let deadline = Instant::now() + Duration::from_secs(5);
            loop {
                if command::poll(handle)
                    .unwrap()
                    .as_array()
                    .unwrap()
                    .iter()
                    .any(|event| event["type"] == "exit")
                {
                    break;
                }
                assert!(Instant::now() < deadline);
                std::thread::sleep(Duration::from_millis(10));
            }
        }
        let before = Instant::now();
        command::stop(handle).unwrap();
        assert!(before.elapsed() < Duration::from_secs(2));
        assert!(command::poll(handle).is_err());
        command::stop(handle).unwrap();
    }
    std::fs::remove_dir_all(root).unwrap();
}
