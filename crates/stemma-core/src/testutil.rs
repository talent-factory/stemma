//! Helpers shared by the unit tests of the crate.

use std::error::Error;
use std::fmt;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use crate::conflict::{marker_text, Merge};
use crate::object::{
    Blob, BlobId, Commit, Commit2, CommitId, FileMode, Kind, ObjectId, Tree, TreeEntry, TreeId,
};
use crate::repository::Repository;
use crate::signature::{PublicKey, SignError, Signature, Signer, NAMESPACE};
use crate::store::{sealed, FsObjectStore, ObjectStore, RawObject, StoreError};

/// Opens a file so that its time of modification can be set. On Unix the owner may set it on a
/// handle for reading.
#[cfg(not(windows))]
pub(crate) fn open_to_set_time(path: &Path) -> io::Result<fs::File> {
    fs::File::open(path)
}

/// Opens a file so that its time of modification can be set. `SetFileTime` needs a handle with
/// the right to write attributes, and an object file is read-only, so a handle for writing is
/// refused; the right to write attributes alone is granted.
#[cfg(windows)]
pub(crate) fn open_to_set_time(path: &Path) -> io::Result<fs::File> {
    use std::os::windows::fs::OpenOptionsExt;
    // The value from `winnt.h`; the standard library does not export it.
    const FILE_WRITE_ATTRIBUTES: u32 = 0x0100;
    fs::OpenOptions::new()
        .access_mode(FILE_WRITE_ATTRIBUTES)
        .open(path)
}

/// Makes a symbolic link to a file and says whether it did. Without the right to create one
/// (a process without developer mode: the error `ERROR_PRIVILEGE_NOT_HELD`), the test must stop,
/// and prints that it did. On a CI run (`CI` is set) the right is there, so a failure is a
/// failure and not a skip. Any other error is a failure everywhere.
#[cfg(windows)]
pub(crate) fn symbolic_link(target: &Path, link: &Path) -> bool {
    const ERROR_PRIVILEGE_NOT_HELD: i32 = 1314;
    match std::os::windows::fs::symlink_file(target, link) {
        Ok(()) => true,
        Err(error)
            if error.raw_os_error() == Some(ERROR_PRIVILEGE_NOT_HELD)
                && std::env::var_os("CI").is_none() =>
        {
            eprintln!("skipped: no right to create symbolic links ({error})");
            false
        }
        Err(error) => panic!("cannot create a symbolic link: {error}"),
    }
}

/// Makes a junction to a directory, which needs no right.
#[cfg(windows)]
pub(crate) fn junction(target: &Path, link: &Path) {
    let output = std::process::Command::new("cmd")
        .arg("/C")
        .arg("mklink")
        .arg("/J")
        .arg(link)
        .arg(target)
        .output()
        .expect("cannot start cmd");
    assert!(
        output.status.success(),
        "mklink /J failed: {}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
}

/// A directory below the system temp directory that is removed on drop. A directory left by an
/// earlier run that crashed is cleared first.
pub(crate) struct TempDir(PathBuf);

impl TempDir {
    pub(crate) fn new() -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let path = std::env::temp_dir().join(format!(
            "stemma-test-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = fs::remove_dir_all(&path);
        fs::create_dir_all(&path).expect("create temp dir");
        Self(path)
    }

    pub(crate) fn path(&self) -> &Path {
        &self.0
    }

    pub(crate) fn store(&self) -> FsObjectStore {
        FsObjectStore::new(self.path())
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

/// Replaces a read-only object file with other content.
pub(crate) fn overwrite(path: &Path, bytes: &[u8]) {
    if cfg!(windows) {
        // Windows refuses to remove a read-only file.
        let mut permissions = fs::metadata(path).expect("inspect object").permissions();
        #[expect(
            clippy::permissions_set_readonly_false,
            reason = "Windows has no other bits, and the file is removed next"
        )]
        permissions.set_readonly(false);
        fs::set_permissions(path, permissions).expect("make object writable");
    }
    fs::remove_file(path).expect("remove object");
    fs::write(path, bytes).expect("write object");
}

/// Damages an object file the way a fault does: other content, and still read-only, because the
/// store wrote the file read-only. A rename onto it fails on Windows.
pub(crate) fn damage(path: &Path, bytes: &[u8]) {
    overwrite(path, bytes);
    let mut permissions = fs::metadata(path).expect("inspect object").permissions();
    permissions.set_readonly(true);
    fs::set_permissions(path, permissions).expect("make object read-only");
}

/// The deepest link of the chain that [`FaultyStore`] makes: it is the cause of [`DiskError`].
#[derive(Debug)]
pub(crate) struct DeepCause;

impl fmt::Display for DeepCause {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("the deepest cause")
    }
}

impl Error for DeepCause {}

/// An error of the file system with a cause of its own. The `io::Error` that holds it prints
/// this message, and its `source` is [`DeepCause`], so that a chain has a link below the one
/// that the message of a wrapper prints.
#[derive(Debug)]
pub(crate) struct DiskError;

impl fmt::Display for DiskError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("the disk failed")
    }
}

impl Error for DiskError {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        Some(&DeepCause)
    }
}

/// The message that [`FaultyStore`] errors end in.
pub(crate) const DISK_MESSAGE: &str = "the disk failed";

/// A store that fails the same way on every system, which a real file system does not: the same
/// failure of the file system has another error kind on Windows than on Unix. Reading fails when
/// `fail_get` is set and writing a tree when `fail_put` is set; everything else goes to a real
/// store, so a test can build the state that it needs first.
pub(crate) struct FaultyStore {
    pub(crate) inner: FsObjectStore,
    pub(crate) fail_get: bool,
    pub(crate) fail_put: bool,
}

impl FaultyStore {
    pub(crate) fn new(inner: FsObjectStore, fail_get: bool, fail_put: bool) -> Self {
        Self {
            inner,
            fail_get,
            fail_put,
        }
    }

    fn failure() -> StoreError {
        StoreError::Io {
            operation: "read the object file",
            path: PathBuf::from("objects/b3/00/faulty"),
            source: io::Error::other(DiskError),
        }
    }
}

impl sealed::Sealed for FaultyStore {}

impl ObjectStore for FaultyStore {
    fn put_blob(&self, blob: &Blob) -> Result<BlobId, StoreError> {
        self.inner.put_blob(blob)
    }

    fn put_tree(&self, tree: &Tree) -> Result<TreeId, StoreError> {
        if self.fail_put {
            Err(Self::failure())
        } else {
            self.inner.put_tree(tree)
        }
    }

    fn put_commit(&self, commit: &Commit) -> Result<CommitId, StoreError> {
        self.inner.put_commit(commit)
    }

    fn get(&self, id: &ObjectId) -> Result<Option<RawObject>, StoreError> {
        if self.fail_get {
            Err(Self::failure())
        } else {
            self.inner.get(id)
        }
    }

    fn contains(&self, id: &ObjectId) -> Result<bool, StoreError> {
        self.inner.contains(id)
    }
}

/// Stores a `commit2` without parents that holds two files. `a.txt` is `one` on the first side,
/// `base` at the base, and `two` on the second side, so it is a conflict of two sides; `b.txt` is
/// `same` in every tree. Returns the commit and the text that shows the conflict at `a.txt`
/// (ADR-010), which is what a working directory holds for an unchanged conflict.
pub(crate) fn conflicted_commit(repository: &Repository) -> (CommitId, Vec<u8>) {
    let store = repository.objects();
    let tree = |a: &str| {
        let blob = |content: &str| store.put_blob(&Blob::new(content)).unwrap();
        let entries = vec![
            TreeEntry::file("a.txt", FileMode::File, blob(a)).unwrap(),
            TreeEntry::file("b.txt", FileMode::File, blob("same\n")).unwrap(),
        ];
        store.put_tree(&Tree::try_new(entries).unwrap()).unwrap()
    };
    let commit = Commit2::try_new(
        vec![tree("one\n"), tree("base\n"), tree("two\n")],
        vec![],
        crate::change::ChangeId::generate().unwrap(),
        crate::Actor::human("daniel").unwrap(),
        1_700_000_000,
        "",
    )
    .unwrap();
    let id = CommitId::new(store.put_raw(Kind::Commit2, &commit.encode()).unwrap());
    let sum =
        Merge::try_from_terms(vec![Some(&b"one\n"[..]), Some(b"base\n"), Some(b"two\n")]).unwrap();
    (id, marker_text(&sum).unwrap())
}

/// Writes a remote reference below the metadata directory `root`, as a fetch will: `name` is the
/// path below `refs/remotes`, such as `origin/heads/main`. The record entry is a fixed hash.
pub(crate) fn write_remote_ref(root: &Path, name: &str, commit: CommitId) {
    let reference = crate::remote::RemoteRef {
        commit,
        entry: format!("b3:{}", "e".repeat(64))
            .parse()
            .expect("a valid hash"),
    };
    let path = root.join("refs/remotes").join(name);
    fs::create_dir_all(path.parent().expect("a name with a directory")).expect("create dirs");
    fs::write(path, reference.encode()).expect("write the remote reference");
}

/// A signer that makes the signatures of a token key in process, from a fixed seed, as a hardware
/// token does: the Ed25519 signature covers the hash of the application, the flags, the counter,
/// and the hash of the data. A test chooses the flags; `0x01` says that a user touched the token.
pub(crate) struct TokenSigner {
    pair: ssh_key::private::Ed25519Keypair,
    flags: u8,
    counter: u32,
}

impl TokenSigner {
    /// The application that `ssh-keygen -t ed25519-sk` gives a key.
    const APPLICATION: &'static str = "ssh:";

    pub(crate) fn new(seed: u8, flags: u8) -> Self {
        Self {
            pair: ssh_key::private::Ed25519Keypair::from_seed(&[seed; 32]),
            flags,
            counter: 7,
        }
    }

    /// The same key at another count: a token counts its signatures.
    pub(crate) fn at_count(self, counter: u32) -> Self {
        Self { counter, ..self }
    }

    fn key_data(&self) -> ssh_key::public::KeyData {
        ssh_key::public::SkEd25519::new(self.pair.public, Self::APPLICATION).into()
    }

    pub(crate) fn public(&self) -> PublicKey {
        let key = ssh_key::PublicKey::from(self.key_data());
        PublicKey::from_openssh(&key.to_openssh().unwrap()).unwrap()
    }
}

impl Signer for TokenSigner {
    fn sign(&self, message: &[u8]) -> Result<Signature, SignError> {
        use ssh_key::{Algorithm, HashAlg, LineEnding, SshSig};
        let data = SshSig::signed_data(NAMESPACE, HashAlg::Sha512, message).unwrap();
        let mut trailer = vec![self.flags];
        trailer.extend(self.counter.to_be_bytes());
        let mut signed = HashAlg::Sha256.digest(Self::APPLICATION.as_bytes());
        signed.extend(&trailer);
        signed.extend(HashAlg::Sha256.digest(&data));
        // The bound brings the method of the trait `Signer` of a crate that is no dependency.
        fn raw(key: &impl ssh_key::SigningKey, data: &[u8]) -> ssh_key::Signature {
            key.try_sign(data).unwrap()
        }
        let inner = raw(&ssh_key::PrivateKey::from(self.pair.clone()), &signed);
        let mut bytes = inner.as_bytes().to_vec();
        bytes.extend(trailer);
        let signature = ssh_key::Signature::new(Algorithm::SkEd25519, bytes).unwrap();
        let armored = SshSig::new(self.key_data(), NAMESPACE, HashAlg::Sha512, signature)
            .unwrap()
            .to_pem(LineEnding::LF)
            .unwrap();
        Ok(Signature::from_armored(&armored).unwrap())
    }
}
