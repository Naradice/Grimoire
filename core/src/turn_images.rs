//! Images a chat turn carries. The plugin keeps their bytes in the vault, under
//! `.grimoire/attachments/<sha256>.<ext>`, and a turn names the file rather than sending
//! the bytes: the HTTP body stays small, and Core reads only what it has checked.

use serde::Deserialize;
use serde_json::{Value, json};
use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};

const ATTACHMENTS: [&str; 2] = [".grimoire", "attachments"];
pub(crate) const MAX_IMAGES: usize = 10;
pub(crate) const MAX_IMAGE_BYTES: u64 = 10 * 1024 * 1024;

/// What a client names: the file name inside the attachments folder, nothing more.
#[derive(Clone, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct TurnImageInput {
    pub file: String,
}

/// An image Core has checked: a file below the attachments folder whose bytes are of the
/// type its name says.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ProviderImage {
    pub path: PathBuf,
    pub media_type: &'static str,
}

impl ProviderImage {
    /// The shape the Claude worker reads from a turn frame.
    pub(crate) fn frame(images: &[ProviderImage]) -> Value {
        Value::Array(images.iter()
            .map(|image| json!({ "path": image.path, "mediaType": image.media_type }))
            .collect())
    }
}

/// Codex reads the images first and the prompt after them.
pub(crate) fn codex_input(prompt: &str, images: &[ProviderImage]) -> Value {
    let mut input: Vec<Value> = images.iter()
        .map(|image| json!({ "type": "localImage", "path": image.path }))
        .collect();
    input.push(json!({ "type": "text", "text": prompt, "text_elements": [] }));
    Value::Array(input)
}

/// `None` when anything named cannot be given; the caller refuses the turn without saying why.
pub(crate) fn resolve(inputs: &[TurnImageInput], root: &Path) -> Option<Vec<ProviderImage>> {
    if inputs.len() > MAX_IMAGES {
        return None;
    }
    if inputs.is_empty() {
        return Some(Vec::new());
    }
    let mut folder = root.to_path_buf();
    folder.extend(ATTACHMENTS);
    let canonical_folder = fs::canonicalize(&folder).ok()?;
    inputs.iter().map(|input| {
        let (media_type, extension) = media_type_of(&input.file)?;
        let path = folder.join(&input.file);
        let canonical = fs::canonicalize(&path).ok()?;
        let meta = fs::metadata(&canonical).ok()?;
        if !canonical.starts_with(&canonical_folder) || !meta.is_file()
            || meta.len() == 0 || meta.len() > MAX_IMAGE_BYTES
        {
            return None;
        }
        let mut head = [0u8; 16];
        let read = fs::File::open(&canonical).ok()?.read(&mut head).ok()?;
        is_image(extension, &head[..read]).then_some(ProviderImage { path, media_type })
    }).collect()
}

/// `<64 hex>.<png|jpg|gif|webp>`, as the plugin writes it.
fn media_type_of(file: &str) -> Option<(&'static str, &str)> {
    let (stem, extension) = file.split_once('.')?;
    if stem.len() != 64 || !stem.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')) {
        return None;
    }
    let media_type = match extension {
        "png" => "image/png",
        "jpg" => "image/jpeg",
        "gif" => "image/gif",
        "webp" => "image/webp",
        _ => return None,
    };
    Some((media_type, extension))
}

fn is_image(extension: &str, head: &[u8]) -> bool {
    match extension {
        "png" => head.starts_with(&[0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a]),
        "jpg" => head.starts_with(&[0xff, 0xd8, 0xff]),
        "gif" => head.starts_with(b"GIF87a") || head.starts_with(b"GIF89a"),
        "webp" => head.len() >= 12 && &head[..4] == b"RIFF" && &head[8..12] == b"WEBP",
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const PNG: [u8; 8] = [0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a];

    fn name(extension: &str) -> String {
        format!("{}.{extension}", "ab".repeat(32))
    }

    fn input(file: &str) -> TurnImageInput {
        TurnImageInput { file: file.to_owned() }
    }

    fn vault(label: &str) -> PathBuf {
        let root = std::env::temp_dir().join(format!("grimoire-images-{label}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(root.join(".grimoire").join("attachments")).unwrap();
        root
    }

    #[test]
    fn a_stored_image_is_resolved_and_anything_else_is_refused() {
        let root = vault("resolve");
        let folder = root.join(".grimoire").join("attachments");
        fs::write(folder.join(name("png")), PNG).unwrap();
        fs::write(folder.join(name("jpg")), PNG).unwrap(); // bytes of another type
        fs::write(folder.join(name("gif")), b"").unwrap();
        fs::write(root.join("secret.png"), PNG).unwrap();
        let big = fs::File::create(folder.join(name("webp"))).unwrap();
        big.set_len(MAX_IMAGE_BYTES + 1).unwrap();

        let ok = resolve(&[input(&name("png"))], &root).unwrap();
        assert_eq!(ok[0].media_type, "image/png");
        assert_eq!(ok[0].path, folder.join(name("png")));

        for refused in [
            name("jpg"), name("gif"), name("webp"), name("bmp"), "../../secret.png".to_owned(),
            "secret.png".to_owned(), format!("..\\{}", name("png")), format!("sub/{}", name("png")),
            "ABCD.png".to_owned(), format!("{}.png", "AB".repeat(32)), name("png").replace("ab", "ac"),
        ] {
            assert!(resolve(&[input(&refused)], &root).is_none(), "{refused:?} was accepted");
        }
        let many: Vec<_> = (0..=MAX_IMAGES).map(|_| input(&name("png"))).collect();
        assert!(resolve(&many, &root).is_none());
        fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn a_vault_without_attachments_gives_none() {
        let root = std::env::temp_dir().join(format!("grimoire-images-none-{}", std::process::id()));
        fs::create_dir_all(&root).unwrap();
        assert!(resolve(&[input(&name("png"))], &root).is_none());
        assert_eq!(resolve(&[], &root), Some(Vec::new()));
        fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn codex_gets_the_images_before_the_text() {
        let images = [ProviderImage { path: PathBuf::from("a.png"), media_type: "image/png" }];
        let input = codex_input("look", &images);
        assert_eq!(input[0], json!({ "type": "localImage", "path": "a.png" }));
        assert_eq!(input[1]["text"], "look");
        assert_eq!(codex_input("only", &[]).as_array().unwrap().len(), 1);
    }
}
