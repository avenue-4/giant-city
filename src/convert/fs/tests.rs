use std::io::ErrorKind;
use std::path::{Path, PathBuf};

use super::*;
use crate::convert::test_support::tempdir;

fn p(path: &str) -> PathBuf {
    PathBuf::from(path)
}

#[test]
fn lexical_folds_dots_without_touching_the_disk() {
    assert_eq!(lexical(Path::new("/a/./b/../c")), p("/a/c"));
    assert_eq!(lexical(Path::new("/a/b/../../..")), p("/"));
    assert_eq!(lexical(Path::new("a/../../b")), p("../b"));
}

#[test]
fn a_memory_file_reads_back_and_is_listed_sorted_with_its_kind() {
    let fs = MemFs::new();
    fs.insert("/r/b.sc4", b"b".to_vec());
    fs.insert("/r/a.sc4", b"a".to_vec());
    fs.create_dir_all(Path::new("/r/sub")).unwrap();
    assert_eq!(fs.read(Path::new("/r/a.sc4")).unwrap(), b"a");
    let listed = fs.list(Path::new("/r")).unwrap();
    assert_eq!(
        listed,
        vec![
            Entry { path: p("/r/a.sc4"), kind: EntryKind::File },
            Entry { path: p("/r/b.sc4"), kind: EntryKind::File },
            Entry { path: p("/r/sub"), kind: EntryKind::Dir },
        ]
    );
    // Only the direct children are listed.
    fs.insert("/r/sub/deep.sc4", b"d".to_vec());
    assert_eq!(fs.list(Path::new("/r")).unwrap().len(), 3);
}

#[test]
fn relative_and_dotted_memory_paths_name_the_same_file() {
    let fs = MemFs::new();
    fs.insert("r/x", b"1".to_vec());
    assert_eq!(fs.read(Path::new("/r/./y/../x")).unwrap(), b"1");
    assert_eq!(fs.absolute(Path::new("r/x")).unwrap(), p("/r/x"));
    assert_eq!(fs.canonicalize(Path::new("/r/../r/x")).unwrap(), p("/r/x"));
    assert_eq!(fs.canonicalize(Path::new("/r/none")).unwrap_err().kind(), ErrorKind::NotFound);
}

#[test]
fn a_memory_write_needs_its_folder_and_never_replaces_a_folder() {
    let fs = MemFs::new();
    assert_eq!(fs.write(Path::new("/nowhere/x"), b"1").unwrap_err().kind(), ErrorKind::NotFound);
    fs.create_dir_all(Path::new("/r/d")).unwrap();
    fs.write(Path::new("/r/x"), b"1").unwrap();
    fs.write(Path::new("/r/x"), b"2").unwrap();
    assert_eq!(fs.read(Path::new("/r/x")).unwrap(), b"2");
    assert!(fs.write(Path::new("/r/d"), b"1").is_err());
    assert_eq!(fs.kind(Path::new("/r/d")), Some(EntryKind::Dir));
    assert!(fs.read(Path::new("/r/d")).is_err());
    assert!(fs.list(Path::new("/r/x")).is_err());
    assert_eq!(fs.list(Path::new("/r/none")).unwrap_err().kind(), ErrorKind::NotFound);
}

#[test]
fn a_memory_rename_moves_a_whole_folder_and_refuses_to_replace() {
    let fs = MemFs::new();
    fs.insert("/r/.staging/a.sc4", b"a".to_vec());
    fs.insert("/r/.staging/sub/b", b"b".to_vec());
    fs.insert("/r/taken/x", b"x".to_vec());
    assert_eq!(
        fs.rename(Path::new("/r/.staging"), Path::new("/r/taken")).unwrap_err().kind(),
        ErrorKind::AlreadyExists
    );
    assert_eq!(fs.rename(Path::new("/r/none"), Path::new("/r/out")).unwrap_err().kind(), ErrorKind::NotFound);
    // A folder cannot move inside itself, nor into a folder that does not exist.
    assert!(fs.rename(Path::new("/r/.staging"), Path::new("/r/.staging/in")).is_err());
    assert!(fs.rename(Path::new("/r/.staging"), Path::new("/q/out")).is_err());
    fs.rename(Path::new("/r/.staging"), Path::new("/r/out")).unwrap();
    assert_eq!(fs.read(Path::new("/r/out/sub/b")).unwrap(), b"b");
    assert_eq!(fs.kind(Path::new("/r/.staging")), None);
    assert_eq!(fs.kind(Path::new("/r/.staging/a.sc4")), None);
    // The neighbours of the moved folder stay.
    assert_eq!(fs.read(Path::new("/r/taken/x")).unwrap(), b"x");
}

#[test]
fn a_memory_remove_takes_everything_under_a_folder_and_only_that() {
    let fs = MemFs::new();
    fs.insert("/r/d/a", b"a".to_vec());
    fs.insert("/r/d/e/b", b"b".to_vec());
    fs.insert("/r/dd", b"keep".to_vec());
    fs.remove(Path::new("/r/d")).unwrap();
    assert_eq!(fs.paths(), vec![p("/"), p("/r"), p("/r/dd")]);
    assert_eq!(fs.remove(Path::new("/r/d")).unwrap_err().kind(), ErrorKind::NotFound);
    assert!(fs.remove(Path::new("/")).is_err());
    fs.remove(Path::new("/r/dd")).unwrap();
    assert_eq!(fs.kind(Path::new("/r/dd")), None);
}

#[test]
fn memory_folders_are_made_one_or_all_at_once() {
    let fs = MemFs::new();
    assert_eq!(fs.create_dir(Path::new("/a/b")).unwrap_err().kind(), ErrorKind::NotFound);
    fs.create_dir(Path::new("/a")).unwrap();
    assert_eq!(fs.create_dir(Path::new("/a")).unwrap_err().kind(), ErrorKind::AlreadyExists);
    fs.create_dir_all(Path::new("/a/b/c")).unwrap();
    fs.create_dir_all(Path::new("/a/b/c")).unwrap();
    assert_eq!(fs.kind(Path::new("/a/b")), Some(EntryKind::Dir));
    fs.insert("/f", b"".to_vec());
    assert!(fs.create_dir_all(Path::new("/f/g")).is_err());
    assert_eq!(fs.kind(Path::new("/f")), Some(EntryKind::File));
}

#[test]
fn an_archive_round_trips_the_files_of_a_folder_and_nothing_else() {
    let fs = MemFs::new();
    fs.insert("/region/City - A.sc4", vec![1, 2, 3]);
    fs.insert("/region/config.bmp", vec![4]);
    fs.insert("/region/sub/empty", Vec::new());
    fs.insert("/other/x", vec![9]);
    let archive = RegionArchive::of(&fs, Path::new("/region"));
    assert_eq!(
        archive.files,
        vec![
            ("City - A.sc4".to_owned(), vec![1, 2, 3]),
            ("config.bmp".to_owned(), vec![4]),
            ("sub/empty".to_owned(), Vec::new()),
        ]
    );
    let bytes = archive.encode();
    assert_eq!(&bytes[..6], b"AVRA\x01\x00");
    assert_eq!(RegionArchive::decode(&bytes), Some(archive.clone()));
    let back = MemFs::new();
    archive.unpack(&back, Path::new("/in")).unwrap();
    assert_eq!(back.read(Path::new("/in/sub/empty")).unwrap(), Vec::<u8>::new());
    assert_eq!(RegionArchive::of(&back, Path::new("/in")), archive);
}

#[test]
fn a_damaged_or_escaping_archive_is_refused() {
    let one = |path: &str| RegionArchive { files: vec![(path.to_owned(), vec![7])] }.encode();
    let good = one("a/b");
    assert!(RegionArchive::decode(&good).is_some());
    // Every truncation, a trailing byte, another magic or version.
    for cut in 0..good.len() {
        assert_eq!(RegionArchive::decode(&good[..cut]), None, "cut at {cut}");
    }
    let mut long = good.clone();
    long.push(0);
    assert_eq!(RegionArchive::decode(&long), None);
    let mut magic = good.clone();
    magic[0] = b'X';
    assert_eq!(RegionArchive::decode(&magic), None);
    let mut version = good.clone();
    version[4] = 2;
    assert_eq!(RegionArchive::decode(&version), None);
    // Paths that would land outside the folder the archive is unpacked in.
    for bad in ["", "/etc/passwd", "../x", "a/../../x", "a//b", "a/"] {
        assert_eq!(RegionArchive::decode(&one(bad)), None, "{bad:?}");
    }
    // A path that is not UTF-8.
    let mut latin = one("ab");
    let at = latin.len() - 4 - 1 - 2;
    latin[at] = 0xff;
    assert_eq!(RegionArchive::decode(&latin), None);
}

#[test]
fn a_huge_declared_count_does_not_allocate_or_panic() {
    let mut bytes = b"AVRA\x01\x00".to_vec();
    bytes.extend_from_slice(&u32::MAX.to_le_bytes());
    assert_eq!(RegionArchive::decode(&bytes), None);
}

#[test]
fn a_job_sees_its_region_and_hands_back_only_what_it_wrote() {
    let input = RegionArchive { files: vec![("City.sc4".to_owned(), vec![1]), ("config.bmp".to_owned(), vec![2])] };
    let fs = HostFs::from_input(&input.encode()).unwrap();
    assert_eq!(fs.read(Path::new("/region/City.sc4")).unwrap(), vec![1]);
    assert_eq!(fs.list(Path::new(HostFs::REGION)).unwrap().len(), 2);
    assert_eq!(fs.output(), RegionArchive::default());
    fs.create_dir_all(Path::new("/converted")).unwrap();
    fs.write(Path::new("/converted/Giant.sc4"), &[5]).unwrap();
    fs.create_dir(Path::new("/converted/.staging")).unwrap();
    fs.write(Path::new("/converted/.staging/x"), &[6]).unwrap();
    fs.rename(Path::new("/converted/.staging/x"), Path::new("/converted/y")).unwrap();
    fs.remove(Path::new("/converted/.staging")).unwrap();
    assert_eq!(fs.kind(Path::new("/converted/y")), Some(EntryKind::File));
    assert_eq!(fs.absolute(Path::new("converted/./y")).unwrap(), p("/converted/y"));
    assert_eq!(fs.canonicalize(Path::new("/converted/y")).unwrap(), p("/converted/y"));
    assert_eq!(fs.output().files, vec![("Giant.sc4".to_owned(), vec![5]), ("y".to_owned(), vec![6])]);
    assert!(HostFs::from_input(b"not an archive").is_none());
}

#[test]
fn an_archive_holding_a_file_and_a_path_under_it_is_refused_without_a_panic() {
    let clash = RegionArchive { files: vec![("a".to_owned(), vec![1]), ("a/b".to_owned(), vec![2])] };
    let bytes = clash.encode();
    assert_eq!(RegionArchive::decode(&bytes), Some(clash.clone()));
    assert!(clash.unpack(&MemFs::new(), Path::new("/in")).is_err());
    assert!(HostFs::from_input(&bytes).is_none());
    assert!(HostFs::of_region(&clash).is_err());
    // The other way round: a folder, then a file of the same name.
    let clash = RegionArchive { files: vec![("a/b".to_owned(), vec![2]), ("a".to_owned(), vec![1])] };
    assert!(clash.unpack(&MemFs::new(), Path::new("/in")).is_err());
}

#[test]
fn the_operating_systems_file_system_behaves_like_the_memory_one() {
    let dir = tempdir().unwrap();
    let root = dir.path();
    let fs = StdFs;
    fs.create_dir_all(&root.join("r/sub")).unwrap();
    fs.write(&root.join("r/b"), b"b").unwrap();
    fs.write(&root.join("r/a"), b"a").unwrap();
    assert_eq!(fs.create_dir(&root.join("r")).unwrap_err().kind(), ErrorKind::AlreadyExists);
    let listed = fs.list(&root.join("r")).unwrap();
    assert_eq!(listed.iter().map(|e| e.kind).collect::<Vec<_>>(), [EntryKind::File, EntryKind::File, EntryKind::Dir]);
    assert!(listed.windows(2).all(|w| w[0].path < w[1].path));
    fs.rename(&root.join("r/a"), &root.join("r/sub/a")).unwrap();
    assert_eq!(fs.read(&root.join("r/sub/a")).unwrap(), b"a");
    assert_eq!(fs.kind(&root.join("r/a")), None);
    fs.remove(&root.join("r/sub")).unwrap();
    fs.remove(&root.join("r/b")).unwrap();
    assert!(fs.list(&root.join("r")).unwrap().is_empty());
    assert_eq!(fs.absolute(&root.join("r/./x/..")).unwrap(), fs.absolute(&root.join("r")).unwrap());
}

#[cfg(unix)]
#[test]
fn a_link_to_a_folder_is_never_entered_and_a_link_to_a_file_reads_as_the_file() {
    let dir = tempdir().unwrap();
    let root = dir.path();
    std::fs::create_dir(root.join("real")).unwrap();
    std::fs::write(root.join("file"), b"f").unwrap();
    std::os::unix::fs::symlink(root.join("real"), root.join("dir-link")).unwrap();
    std::os::unix::fs::symlink(root.join("file"), root.join("file-link")).unwrap();
    assert_eq!(StdFs.kind(&root.join("dir-link")), Some(EntryKind::Other));
    assert_eq!(StdFs.kind(&root.join("file-link")), Some(EntryKind::File));
    assert_eq!(StdFs.read(&root.join("file-link")).unwrap(), b"f");
    // Removing a link to a folder removes the link, never what it points at.
    StdFs.remove(&root.join("dir-link")).unwrap();
    assert_eq!(StdFs.kind(&root.join("real")), Some(EntryKind::Dir));
}
