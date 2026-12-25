//! Guest image catalogue, download, and hash verification.
//!
//! The catalogue is a static `images.toml` (compiled in via `include_str!`)
//! mapping `(arch, os)` pairs to a download URL and a checksum URL (SHA-256
//! or SHA-512 SUMS file). [`get_image`] picks the row matching the requested
//! [`Machine`], downloads both files into `cache_dir/vm/images/` if absent,
//! verifies the hash, fetches a cached file again where the check fails,
//! syncs the cache, and returns a [`VmImage`] pointing at the cached file.

use lusid_fs::{self as fs, FsError};
use lusid_http::{HttpClient, HttpError};
use lusid_machine::Machine;
use lusid_system::{Arch, Linux, Os};
use serde::{Deserialize, Serialize};
use std::path::PathBuf;
use thiserror::Error;
use tracing::{info, warn};

mod hash;
mod index;

use crate::{
    context::Context,
    image::{
        hash::{VmImageHash, VmImageHashError},
        index::{VmImageIndex, VmImagesList},
    },
    paths::Paths,
};

#[derive(Error, Debug)]
pub enum VmImageError {
    #[error("Failed to load image cache: {0}")]
    CacheLoad(#[from] toml::de::Error),

    #[error(transparent)]
    Hash(#[from] VmImageHashError),

    #[error(transparent)]
    Http(#[from] HttpError),

    #[error(transparent)]
    Fs(#[from] FsError),

    /// `images.toml` lists no image for the machine's architecture and OS.
    #[error("lusid has no VM image for a machine of the architecture {arch} and the OS {os}")]
    NoImage { arch: Arch, os: Os },
}

pub async fn get_images_list() -> Result<VmImagesList, VmImageError> {
    let images_str = include_str!("../../images.toml");
    let images_list: VmImagesList = toml::from_str(images_str)?;
    Ok(images_list)
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct VmImage {
    pub arch: Arch,
    pub linux: Linux,
    pub image_path: PathBuf,
    pub user: String,
    pub ready_check: Option<String>,
}

impl VmImage {
    // Note(cc): VMs are Linux-only today. The `Os::Linux(_)` narrowing is
    // deliberate - the `_ => unimplemented!()` arm would fire if `images.toml`
    // ever lists a non-Linux `os:` value, which isn't a supported state. If
    // FreeBSD/etc. guests are ever added, this needs a real error path.
    pub fn new(paths: &Paths, image_index: VmImageIndex) -> Self {
        let image_path = paths.image_file(&image_index.to_image_file_name());
        let VmImageIndex {
            arch,
            os,
            image: _,
            hash: _,
            user,
            ready_check,
        } = image_index;
        match os {
            Os::Linux(linux) => VmImage {
                arch,
                linux,
                image_path,
                user,
                ready_check,
            },
            _ => {
                unimplemented!()
            }
        }
    }
}

pub async fn get_image(ctx: &mut Context, machine: &Machine) -> Result<VmImage, VmImageError> {
    let image_index = find_image_index_for_machine(machine).await?;

    info!("image: {:?}", image_index);

    info!("fetching...");

    let http_client = ctx.http_client().clone();
    fetch_image(&http_client, ctx.paths(), &image_index).await?;

    info!("fetched.");

    let image = get_image_from_index(ctx, image_index);

    Ok(image)
}

/// The name of the login the image of `machine` makes for itself, read from
/// `images.toml` alone: nothing is fetched.
pub async fn image_user(machine: &Machine) -> Result<String, VmImageError> {
    Ok(find_image_index_for_machine(machine).await?.user)
}

async fn find_image_index_for_machine(machine: &Machine) -> Result<VmImageIndex, VmImageError> {
    let images_list = get_images_list().await?;
    images_list
        .into_values()
        .find(|image_index| image_index.os == machine.os && image_index.arch == machine.arch)
        .ok_or_else(|| VmImageError::NoImage {
            arch: machine.arch,
            os: machine.os.clone(),
        })
}

/// Put the image and its sums file in the cache, checked and synced.
///
/// A cached file is used where the image passes its check. Where it fails,
/// the files this call did not fetch are removed and fetched: the sums file
/// alone where it does not hold the image's sum, since the image beside it
/// may be whole with a VM's disk over it, and else whichever file was cached.
/// A file this call fetched is upstream's as it stands, which another fetch
/// would not mend, so a call downloads each file once at most.
///
/// Once the check passes, both files and the cache's directories are synced:
/// a VM made over the image then finds it, and a sums file that holds it,
/// after its machine went down.
async fn fetch_image(
    http_client: &HttpClient,
    paths: &Paths,
    image_index: &VmImageIndex,
) -> Result<(), VmImageError> {
    let images_dir = paths.images_dir();
    fs::setup_directory_access(&images_dir).await?;

    let image = CachedFile {
        url: image_index.image.to_url(),
        path: paths.image_file(&image_index.to_image_file_name()),
    };
    let sums = CachedFile {
        url: image_index.hash.to_url(),
        path: paths.image_file(&image_index.to_hash_file_name()),
    };
    let hash = VmImageHash::new(&image_index.hash, &sums.path);

    let image_fetched = image.fetch(http_client).await?;
    let mut sums_fetched = sums.fetch(http_client).await?;
    let mut checked = hash.validate(image_index, &image.path).await;

    if let Err(error) = &checked
        && error.is_of_the_sums_file()
        && !sums_fetched
    {
        warn!(
            path = %sums.path.display(),
            %error,
            "the cached sums file holds no sum for the image and is fetched again"
        );
        sums.fetch_again(http_client).await?;
        sums_fetched = true;
        checked = hash.validate(image_index, &image.path).await;
    }

    if let Err(error @ VmImageHashError::HashMismatch { .. }) = &checked
        && !(image_fetched && sums_fetched)
    {
        warn!(
            image = %image.path.display(),
            image_fetched,
            sums_fetched,
            %error,
            "the cached image fails its check, and what this setup did not fetch is fetched again"
        );
        if !image_fetched {
            image.fetch_again(http_client).await?;
        }
        if !sums_fetched {
            sums.fetch_again(http_client).await?;
        }
        checked = hash.validate(image_index, &image.path).await;
    }
    checked?;

    fs::sync_path(&image.path).await?;
    fs::sync_path(&sums.path).await?;
    // A directory's sync holds the names in it: `images/` for the two files,
    // and each directory above for the one below, up to the directory that
    // holds the cache's own.
    let top = paths.cache_dir().parent().unwrap_or(paths.cache_dir());
    for dir in images_dir.ancestors() {
        fs::sync_path(dir).await?;
        if dir == top {
            break;
        }
    }

    Ok(())
}

/// A file of the cache, and where upstream serves it.
struct CachedFile<'a> {
    url: &'a str,
    path: PathBuf,
}

impl CachedFile<'_> {
    /// Download the file where the cache does not hold its name. Says
    /// whether it did.
    async fn fetch(&self, http_client: &HttpClient) -> Result<bool, VmImageError> {
        if fs::path_exists(&self.path).await? {
            return Ok(false);
        }
        http_client.download_file(self.url, &self.path).await?;
        Ok(true)
    }

    /// Remove the cached file and download it.
    ///
    /// Note(cc): nothing locks the cache, and a start's lock is its
    /// instance's. Two setups of two instances at once over a cache that
    /// fails its check can each come here: the later removal fails on a
    /// name that is gone, or removes the file the other just fetched, which
    /// that one's overlay then lies over until this one's download gives
    /// the name back. The trigger for a lock on the cache: two dev VMs
    /// started at once.
    async fn fetch_again(&self, http_client: &HttpClient) -> Result<(), VmImageError> {
        fs::remove_file(&self.path).await?;
        http_client.download_file(self.url, &self.path).await?;
        Ok(())
    }
}

fn get_image_from_index(ctx: &mut Context, image_index: VmImageIndex) -> VmImage {
    VmImage::new(ctx.paths(), image_index)
}

#[cfg(test)]
mod tests {
    use std::io::{Read, Write};
    use std::net::{TcpListener, TcpStream};
    use std::sync::{Arc, Mutex};

    use sha2::Digest;

    use super::*;
    use crate::image::index::{VmImageHashRef, VmImageRef};

    const IMAGE: &str = "the image, whole";

    /// The line a sums file holds for the image whose bytes are `image`.
    fn sums_of(image: &str) -> String {
        let hex: String = sha2::Sha512::digest(image.as_bytes())
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect();
        format!("{hex}  image.qcow2\n")
    }

    /// An upstream on a local port: it answers `/image.qcow2` with `image`
    /// and `/SHA512SUMS` with `sums`, for as long as the test runs, and
    /// keeps the path of each request.
    ///
    /// Another test may connect here: one that asked for a free port, let it
    /// go, and connects to it once it is this one. So each connection has a
    /// thread of its own, and a request for any other path gets a 404 and is
    /// not kept.
    struct Upstream {
        url: String,
        requests: Arc<Mutex<Vec<String>>>,
    }

    impl Upstream {
        fn serve(image: &str, sums: &str) -> Self {
            let listener = TcpListener::bind("127.0.0.1:0").unwrap();
            let url = format!("http://{}", listener.local_addr().unwrap());
            let requests = Arc::new(Mutex::new(Vec::new()));
            let (image, sums) = (image.to_owned(), sums.to_owned());
            let kept = requests.clone();
            std::thread::spawn(move || {
                std::thread::scope(|answers| {
                    for stream in listener.incoming() {
                        answers.spawn(|| answer(stream.unwrap(), &image, &sums, &kept));
                    }
                });
            });
            Self { url, requests }
        }

        fn requests(&self) -> Vec<String> {
            self.requests.lock().unwrap().clone()
        }

        fn image_index(&self) -> VmImageIndex {
            VmImageIndex {
                arch: Arch::X86_64,
                os: Os::Linux(Linux::Arch),
                image: VmImageRef::Qcow2 {
                    url: format!("{}/image.qcow2", self.url),
                },
                hash: VmImageHashRef::Sha512Sums {
                    url: format!("{}/SHA512SUMS", self.url),
                },
                user: "arch".to_owned(),
                ready_check: None,
            }
        }
    }

    /// Answer the one request `stream` carries, as [`Upstream`] says.
    fn answer(mut stream: TcpStream, image: &str, sums: &str, kept: &Mutex<Vec<String>>) {
        let mut request = [0u8; 4096];
        let Ok(read @ 1..) = stream.read(&mut request) else {
            return;
        };
        let request = String::from_utf8_lossy(&request[..read]).into_owned();
        let path = request.split(' ').nth(1).unwrap_or_default().to_owned();
        let (status, body) = match path.as_str() {
            "/image.qcow2" => ("200 OK", image),
            "/SHA512SUMS" => ("200 OK", sums),
            _ => ("404 Not Found", ""),
        };
        if status == "200 OK" {
            kept.lock().unwrap().push(path);
        }
        write!(
            stream,
            "HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        )
        .unwrap();
    }

    /// A cache in a scratch directory, with nothing in it.
    struct Cache {
        _dir: tempfile::TempDir,
        paths: Paths,
        image: PathBuf,
        sums: PathBuf,
    }

    impl Cache {
        async fn new(image_index: &VmImageIndex) -> Self {
            let dir = tempfile::tempdir().unwrap();
            let at = |name: &str| dir.path().join(name);
            let paths = Paths::new(lusid_ctx::Paths::new(
                at("data"),
                at("cache"),
                at("runtime"),
                at("state"),
            ));
            fs::create_dir(paths.images_dir()).await.unwrap();
            let image = paths.image_file(&image_index.to_image_file_name());
            let sums = paths.image_file(&image_index.to_hash_file_name());
            Self {
                _dir: dir,
                paths,
                image,
                sums,
            }
        }
    }

    /// Three connections that are not the test's: one that ends with nothing
    /// asked, one that asks for a file of another server, and one held open.
    #[tokio::test]
    async fn an_upstream_answers_beside_connections_that_ask_for_none_of_its_files() {
        let upstream = Upstream::serve(IMAGE, &sums_of(IMAGE));
        let image_index = upstream.image_index();
        let cache = Cache::new(&image_index).await;
        let address = upstream.url.strip_prefix("http://").unwrap();
        drop(TcpStream::connect(address).unwrap());
        let mut another = TcpStream::connect(address).unwrap();
        another
            .write_all(b"GET /InRelease HTTP/1.1\r\n\r\n")
            .unwrap();
        let _held = TcpStream::connect(address).unwrap();

        fetch_image(&HttpClient::new(), &cache.paths, &image_index)
            .await
            .unwrap();

        assert_eq!(upstream.requests(), ["/image.qcow2", "/SHA512SUMS"]);
    }

    /// What a machine that went down in an image's download can leave: the
    /// image's name with part of its bytes. The setup that finds it fetches
    /// the image again, so it does not fail, and neither does the next.
    #[tokio::test]
    async fn a_cached_image_whose_bytes_fail_its_check_is_fetched_again_and_does_not_fail_every_setup()
     {
        let upstream = Upstream::serve(IMAGE, &sums_of(IMAGE));
        let image_index = upstream.image_index();
        let cache = Cache::new(&image_index).await;
        std::fs::write(&cache.image, &IMAGE[..7]).unwrap();
        std::fs::write(&cache.sums, sums_of(IMAGE)).unwrap();

        let http_client = HttpClient::new();
        fetch_image(&http_client, &cache.paths, &image_index)
            .await
            .unwrap();

        assert_eq!(std::fs::read_to_string(&cache.image).unwrap(), IMAGE);
        // Both were cached, and a mismatch does not say which is at fault:
        // upstream's image may have moved on from a cached sums file too.
        assert_eq!(upstream.requests(), ["/image.qcow2", "/SHA512SUMS"]);

        // The cache now passes its check, and is used as it is.
        fetch_image(&http_client, &cache.paths, &image_index)
            .await
            .unwrap();
        assert_eq!(upstream.requests().len(), 2);
    }

    /// A sums file that came back empty, or with part of a line, is fetched
    /// again alone: the image beside it may be whole, and a VM's disk may
    /// lie over it.
    #[tokio::test]
    async fn a_cached_sums_file_that_does_not_hold_the_image_is_fetched_again_alone() {
        for part_written in ["", "0123abcd"] {
            let upstream = Upstream::serve(IMAGE, &sums_of(IMAGE));
            let image_index = upstream.image_index();
            let cache = Cache::new(&image_index).await;
            std::fs::write(&cache.image, IMAGE).unwrap();
            std::fs::write(&cache.sums, part_written).unwrap();

            fetch_image(&HttpClient::new(), &cache.paths, &image_index)
                .await
                .unwrap();

            assert_eq!(
                std::fs::read_to_string(&cache.sums).unwrap(),
                sums_of(IMAGE)
            );
            assert_eq!(upstream.requests(), ["/SHA512SUMS"], "{part_written:?}");
        }
    }

    /// Upstream's image moved on between a cached image and the sums file
    /// fetched for it now, or the other way round: the file that was cached
    /// is the stale one, and it alone is fetched again.
    #[tokio::test]
    async fn a_cached_file_that_does_not_match_the_one_fetched_now_is_fetched_again_alone() {
        let upstream = Upstream::serve(IMAGE, &sums_of(IMAGE));
        let image_index = upstream.image_index();

        let cache = Cache::new(&image_index).await;
        std::fs::write(&cache.image, "an older image").unwrap();
        fetch_image(&HttpClient::new(), &cache.paths, &image_index)
            .await
            .unwrap();
        assert_eq!(std::fs::read_to_string(&cache.image).unwrap(), IMAGE);
        assert_eq!(upstream.requests(), ["/SHA512SUMS", "/image.qcow2"]);

        let cache = Cache::new(&image_index).await;
        std::fs::write(&cache.sums, sums_of("an older image")).unwrap();
        fetch_image(&HttpClient::new(), &cache.paths, &image_index)
            .await
            .unwrap();
        assert_eq!(
            std::fs::read_to_string(&cache.sums).unwrap(),
            sums_of(IMAGE)
        );
        assert_eq!(upstream.requests()[2..], ["/image.qcow2", "/SHA512SUMS"]);
    }

    /// Where upstream's image does not match upstream's sums, a fetch
    /// cannot mend it. The setup is refused, and each file was asked for
    /// once: a setup never downloads a file twice.
    #[tokio::test]
    async fn an_image_that_fails_its_check_as_upstream_serves_it_is_refused_with_each_file_fetched_once()
     {
        let upstream = Upstream::serve(IMAGE, &sums_of("another image"));
        let image_index = upstream.image_index();

        // Nothing cached, then what that setup left, then a part-written
        // image beside a sums file that does not hold it.
        let cache = Cache::new(&image_index).await;
        for _ in 0..2 {
            let before = upstream.requests().len();
            let result = fetch_image(&HttpClient::new(), &cache.paths, &image_index).await;
            assert!(
                matches!(
                    result,
                    Err(VmImageError::Hash(VmImageHashError::HashMismatch { .. }))
                ),
                "{result:?}"
            );
            let mut requests = upstream.requests()[before..].to_vec();
            requests.sort();
            assert_eq!(requests, ["/SHA512SUMS", "/image.qcow2"]);
        }

        std::fs::write(&cache.image, &IMAGE[..7]).unwrap();
        std::fs::write(&cache.sums, "").unwrap();
        let before = upstream.requests().len();
        let result = fetch_image(&HttpClient::new(), &cache.paths, &image_index).await;
        assert!(
            matches!(
                result,
                Err(VmImageError::Hash(VmImageHashError::HashMismatch { .. }))
            ),
            "{result:?}"
        );
        assert_eq!(
            upstream.requests()[before..],
            ["/SHA512SUMS", "/image.qcow2"]
        );
    }
}
