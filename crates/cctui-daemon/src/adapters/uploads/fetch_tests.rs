use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};

use sha2::Digest as _;
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};

use super::*;

fn blob_of(content: &[u8]) -> BlobRef {
    BlobRef {
        session: format!("test-{}", uuid::Uuid::new_v4()),
        hash: hex::encode(sha2::Sha256::digest(content)),
        size: content.len() as u64,
    }
}

/// Serves `content`, breaking the first `broken` answers off half way.
async fn serve(content: Vec<u8>, broken: u32) -> (String, Arc<AtomicU32>) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let asked = Arc::new(AtomicU32::new(0));
    let count = asked.clone();
    tokio::spawn(async move {
        loop {
            let (mut sock, _) = listener.accept().await.unwrap();
            let mut request = vec![0u8; 4096];
            let read = sock.read(&mut request).await.unwrap();
            let request = String::from_utf8_lossy(&request[..read]).to_lowercase();
            assert!(request.contains("authorization: bearer mkey"), "{request}");
            let nth = count.fetch_add(1, Ordering::SeqCst);
            let head = format!(
                "HTTP/1.1 200 OK\r\ncontent-length: {}\r\nconnection: close\r\n\r\n",
                content.len()
            );
            sock.write_all(head.as_bytes()).await.unwrap();
            let end = if nth < broken { content.len() / 2 } else { content.len() };
            sock.write_all(&content[..end]).await.unwrap();
            let _ = sock.shutdown().await;
        }
    });
    (url, asked)
}

fn named(name: &str, blob: &BlobRef) -> BootstrapFile {
    BootstrapFile { name: name.to_owned(), content_b64: String::new(), blob: Some(blob.clone()) }
}

#[tokio::test]
async fn a_file_that_breaks_off_is_fetched_again_and_staged_whole() {
    let content: Vec<u8> = (0..3_000_000u32).map(|i| (i % 251) as u8).collect();
    let blob = blob_of(&content);
    let (url, asked) = serve(content.clone(), 1).await;
    fetch(&ServerClient::new(url), "mkey", std::slice::from_ref(&blob)).await.unwrap();
    assert_eq!(asked.load(Ordering::SeqCst), 2, "one answer broke off");

    let frame = DaemonFrameDown::StageFiles {
        request_id: uuid::Uuid::nil(),
        adapter_id: "claude-code".to_owned(),
        local_id: blob.session.clone(),
        uploads: vec![named("a.bin", &blob), named("b.bin", &blob)],
    };
    assert!(missing(&frame).is_empty(), "it is here now");
    let DaemonFrameDown::StageFiles { uploads, .. } = &frame else { unreachable!() };
    let paths = super::super::stage_files(&blob.session, uploads).unwrap();
    assert_eq!(paths.len(), 2);
    for path in &paths {
        assert!(std::fs::read(path).unwrap() == content, "{path}");
    }
    assert_eq!(missing(&frame), std::slice::from_ref(&blob), "and it was moved, not left behind");
    assert!(!incoming(&blob).unwrap().parent().unwrap().exists());
    super::super::remove_session_dir(&blob.session);
    assert!(!Path::new(&paths[0]).exists());
}

/// The same picture in two quick messages of one session: both frames wait for
/// the same content, and the first one staged takes it away.
#[tokio::test]
async fn a_second_frame_with_the_same_file_fetches_it_again() {
    let content = b"the same picture".to_vec();
    let blob = blob_of(&content);
    let (url, asked) = serve(content.clone(), 0).await;
    let client = ServerClient::new(url);
    let one = std::slice::from_ref(&blob);
    let (a, b) = tokio::join!(fetch(&client, "mkey", one), fetch(&client, "mkey", one));
    assert!(a.is_ok() && b.is_ok());
    let frame = |name: &str| DaemonFrameDown::StageFiles {
        request_id: uuid::Uuid::nil(),
        adapter_id: "claude-code".to_owned(),
        local_id: blob.session.clone(),
        uploads: vec![named(name, &blob)],
    };
    let first = super::super::stage_files(&blob.session, &[named("a.png", &blob)]).unwrap();
    assert_eq!(missing(&frame("b.png")), one, "taken by the first, so it is asked for again");
    fetch(&client, "mkey", one).await.unwrap();
    let second = super::super::stage_files(&blob.session, &[named("a.png", &blob)]).unwrap();
    assert_eq!(asked.load(Ordering::SeqCst), 3);
    assert_ne!(first, second);
    for path in first.iter().chain(&second) {
        assert_eq!(std::fs::read(path).unwrap(), content);
    }
    super::super::remove_session_dir(&blob.session);
}

#[tokio::test]
async fn damaged_content_is_never_staged() {
    let blob = blob_of(b"what was sent");
    let (url, _) = serve(b"what came here".to_vec(), 0).await;
    let failed = fetch(&ServerClient::new(url), "mkey", std::slice::from_ref(&blob)).await;
    assert!(failed.is_err());
    assert!(super::super::stage_files(&blob.session, &[named("a", &blob)]).is_err());
    super::super::remove_session_dir(&blob.session);
    let _ = std::fs::remove_dir_all(incoming(&blob).unwrap().parent().unwrap());
}

#[test]
fn a_full_disk_is_said_in_numbers() {
    let mb = 1024 * 1024;
    assert!(check_room(100 * mb, Some(612 * mb)).is_ok());
    let said = check_room(5000 * mb, Some(800 * mb)).unwrap_err().to_string();
    assert!(said.contains("5000 MB") && said.contains("800 MB"), "{said}");
    assert!(check_room(5000 * mb, None).is_ok(), "an unknown disk is tried");
}

#[test]
fn a_name_from_the_wire_stays_in_its_directory() {
    let mut blob = blob_of(b"x");
    blob.session = "../../etc".to_owned();
    assert!(incoming(&blob).is_err());
}
