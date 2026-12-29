use serde_json::Value;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

const MAX_BLOCK_SIZE: usize = 0x00ff_ffff;
static TEMP_COUNTER: AtomicU64 = AtomicU64::new(0);

struct Block {
    kind: u8,
    data: Vec<u8>,
}

fn invalid(message: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message)
}

fn is_lrc_timestamp(value: &str) -> bool {
    let Some((minutes, seconds)) = value.split_once(':') else {
        return false;
    };
    if minutes.is_empty() || !minutes.bytes().all(|byte| byte.is_ascii_digit()) {
        return false;
    }
    let (seconds, fraction) = seconds.split_once('.').unwrap_or((seconds, ""));
    seconds.len() == 2
        && seconds.bytes().all(|byte| byte.is_ascii_digit())
        && (fraction.is_empty()
            || fraction.len() <= 3 && fraction.bytes().all(|byte| byte.is_ascii_digit()))
}

fn is_empty_timed_line(line: &str) -> bool {
    let mut rest = line.trim();
    let mut found_timestamp = false;
    while let Some(after_open) = rest.strip_prefix('[') {
        let Some((timestamp, tail)) = after_open.split_once(']') else {
            return false;
        };
        if !is_lrc_timestamp(timestamp) {
            return false;
        }
        found_timestamp = true;
        rest = tail.trim_start();
    }
    found_timestamp && rest.is_empty()
}

fn normalize_lyrics(lyrics: &str) -> io::Result<String> {
    let lyrics = lyrics.trim_start_matches('\u{feff}');
    let mut output = Vec::new();
    for (index, line) in lyrics.lines().enumerate() {
        if !line.trim_start().starts_with('{') {
            if !is_empty_timed_line(line) {
                output.push(line.to_string());
            }
            continue;
        }
        let value: Value = serde_json::from_str(line).map_err(|error| {
            io::Error::new(
                io::ErrorKind::InvalidData,
                format!("歌词第 {} 行 JSON 无效：{error}", index + 1),
            )
        })?;
        let millis = value.get("t").and_then(Value::as_u64).ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::InvalidData,
                format!("歌词第 {} 行缺少时间戳 t", index + 1),
            )
        })?;
        let parts = value.get("c").and_then(Value::as_array).ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::InvalidData,
                format!("歌词第 {} 行缺少文本数组 c", index + 1),
            )
        })?;
        let mut text = String::new();
        for part in parts {
            let segment = part.get("tx").and_then(Value::as_str).ok_or_else(|| {
                io::Error::new(
                    io::ErrorKind::InvalidData,
                    format!("歌词第 {} 行缺少文本 tx", index + 1),
                )
            })?;
            text.push_str(segment);
        }
        if !text.trim().is_empty() {
            output.push(format!(
                "[{:02}:{:02}.{:02}]{}",
                millis / 60_000,
                millis / 1_000 % 60,
                millis % 1_000 / 10,
                text
            ));
        }
    }
    let mut result = output.join("\n");
    if lyrics.ends_with('\n') {
        result.push('\n');
    }
    if result.trim().is_empty() {
        return Err(invalid("歌词文件为空"));
    }
    Ok(result)
}

fn read_u32(data: &[u8], offset: &mut usize) -> io::Result<usize> {
    let end = offset
        .checked_add(4)
        .ok_or_else(|| invalid("FLAC 标签长度无效"))?;
    let bytes: [u8; 4] = data
        .get(*offset..end)
        .ok_or_else(|| invalid("FLAC 标签不完整"))?
        .try_into()
        .map_err(|_| invalid("FLAC 标签不完整"))?;
    *offset = end;
    Ok(u32::from_le_bytes(bytes) as usize)
}

fn read_field<'a>(data: &'a [u8], offset: &mut usize) -> io::Result<&'a [u8]> {
    let length = read_u32(data, offset)?;
    let end = offset
        .checked_add(length)
        .ok_or_else(|| invalid("FLAC 标签长度无效"))?;
    let field = data
        .get(*offset..end)
        .ok_or_else(|| invalid("FLAC 标签不完整"))?;
    *offset = end;
    Ok(field)
}

fn push_field(output: &mut Vec<u8>, field: &[u8]) -> io::Result<()> {
    let length = u32::try_from(field.len()).map_err(|_| invalid("歌词过长"))?;
    output.extend_from_slice(&length.to_le_bytes());
    output.extend_from_slice(field);
    Ok(())
}

fn update_comments(data: Option<&[u8]>, lyrics: &str) -> io::Result<Vec<u8>> {
    let mut vendor = b"ncmdump-gui".as_slice();
    let mut comments: Vec<&[u8]> = Vec::new();
    if let Some(data) = data {
        let mut offset = 0;
        vendor = read_field(data, &mut offset)?;
        let count = read_u32(data, &mut offset)?;
        if count > data.len() / 4 {
            return Err(invalid("FLAC 标签数量无效"));
        }
        for _ in 0..count {
            let comment = read_field(data, &mut offset)?;
            let key = comment
                .split(|byte| *byte == b'=')
                .next()
                .unwrap_or_default();
            if !key.eq_ignore_ascii_case(b"LYRICS") {
                comments.push(comment);
            }
        }
        if offset != data.len() {
            return Err(invalid("FLAC 标签尾部有多余数据"));
        }
    }
    let mut output = Vec::new();
    push_field(&mut output, vendor)?;
    let count = u32::try_from(comments.len() + 1).map_err(|_| invalid("FLAC 标签数量过多"))?;
    output.extend_from_slice(&count.to_le_bytes());
    for comment in comments {
        push_field(&mut output, comment)?;
    }
    push_field(&mut output, format!("LYRICS={lyrics}").as_bytes())?;
    if output.len() > MAX_BLOCK_SIZE {
        return Err(invalid("歌词超过 FLAC 标签大小限制"));
    }
    Ok(output)
}

fn read_blocks(input: &mut File) -> io::Result<Vec<Block>> {
    let mut magic = [0; 4];
    input.read_exact(&mut magic)?;
    if &magic != b"fLaC" {
        return Err(invalid("输出文件不是 FLAC"));
    }
    let mut blocks = Vec::new();
    loop {
        let mut header = [0; 4];
        input.read_exact(&mut header)?;
        let kind = header[0] & 0x7f;
        if kind == 127 {
            return Err(invalid("FLAC 元数据块类型无效"));
        }
        let length =
            (usize::from(header[1]) << 16) | (usize::from(header[2]) << 8) | usize::from(header[3]);
        let mut data = vec![0; length];
        input.read_exact(&mut data)?;
        if blocks.is_empty() && (kind != 0 || length != 34) {
            return Err(invalid("FLAC 缺少 STREAMINFO"));
        }
        blocks.push(Block { kind, data });
        if header[0] & 0x80 != 0 {
            break;
        }
    }
    Ok(blocks)
}

fn write_blocks(output: &mut File, blocks: &[Block]) -> io::Result<()> {
    output.write_all(b"fLaC")?;
    for (index, block) in blocks.iter().enumerate() {
        let length = block.data.len();
        if length > MAX_BLOCK_SIZE {
            return Err(invalid("FLAC 元数据块过大"));
        }
        output.write_all(&[
            block.kind | if index + 1 == blocks.len() { 0x80 } else { 0 },
            (length >> 16) as u8,
            (length >> 8) as u8,
            length as u8,
        ])?;
        output.write_all(&block.data)?;
    }
    Ok(())
}

fn new_temp_file(path: &Path) -> io::Result<(PathBuf, File)> {
    loop {
        let counter = TEMP_COUNTER.fetch_add(1, Ordering::Relaxed);
        let name = format!(
            ".{}.lyrics-{}-{counter}.tmp",
            path.file_name().unwrap_or_default().to_string_lossy(),
            std::process::id()
        );
        let temp = path.with_file_name(name);
        if temp.with_extension("bak").exists() {
            continue;
        }
        match OpenOptions::new().write(true).create_new(true).open(&temp) {
            Ok(file) => return Ok((temp, file)),
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(error) => return Err(error),
        }
    }
}

pub fn write_lyrics(path: &Path, lyrics: &str) -> io::Result<()> {
    let lyrics = normalize_lyrics(lyrics)?;
    let mut input = File::open(path)?;
    let mut blocks = read_blocks(&mut input)?;
    let comment_index = blocks.iter().position(|block| block.kind == 4);
    let comments = update_comments(
        comment_index.map(|index| blocks[index].data.as_slice()),
        &lyrics,
    )?;
    if let Some(index) = comment_index {
        blocks[index].data = comments;
    } else {
        blocks.insert(
            1,
            Block {
                kind: 4,
                data: comments,
            },
        );
    }

    let (temp_path, mut temp) = new_temp_file(path)?;
    let result = (|| {
        let permissions = input.metadata()?.permissions();
        write_blocks(&mut temp, &blocks)?;
        io::copy(&mut input, &mut temp)?;
        temp.flush()?;
        temp.sync_all()?;
        temp.set_permissions(permissions)?;
        drop(temp);
        drop(input);
        let backup_path = temp_path.with_extension("bak");
        fs::rename(path, &backup_path)?;
        if let Err(error) = fs::rename(&temp_path, path) {
            if let Err(restore_error) = fs::rename(&backup_path, path) {
                return Err(io::Error::new(
                    error.kind(),
                    format!(
                        "替换 FLAC 失败：{error}；原文件保存在 {}，自动恢复失败：{restore_error}",
                        backup_path.display()
                    ),
                ));
            }
            return Err(error);
        }
        let _ = fs::remove_file(backup_path);
        Ok(())
    })();
    if result.is_err() {
        let _ = fs::remove_file(temp_path);
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn converts_json_and_preserves_lrc_lines() {
        let source = "{\"t\":0,\"c\":[{\"tx\":\"作词: \"},{\"tx\":\"某人\",\"li\":\"unused\"}]}\n[00:07.82]已有歌词\n";
        assert_eq!(
            normalize_lyrics(source).unwrap(),
            "[00:00.00]作词: 某人\n[00:07.82]已有歌词\n"
        );
        assert!(normalize_lyrics("{\"t\":0,\"c\":[").is_err());
    }

    #[test]
    fn removes_timestamp_only_lines_without_removing_lyrics() {
        let source = "[00:01.00]\n[00:02.000]  \n[00:03][00:04.50]\t\n[00:05.00]有歌词\n[ti:标题]\n{\"t\":6000,\"c\":[{\"tx\":\"  \"}]}\n{\"t\":7000,\"c\":[{\"tx\":\"另一行\"}]}\n";
        assert_eq!(
            normalize_lyrics(source).unwrap(),
            "[00:05.00]有歌词\n[ti:标题]\n[00:07.00]另一行\n"
        );
        assert!(normalize_lyrics("[00:01.00]\n[00:02.00] \n").is_err());
    }

    #[test]
    fn replaces_lyrics_without_changing_audio_or_other_tags() {
        let root = std::env::temp_dir().join(format!("flac-lyrics-{}", std::process::id()));
        fs::create_dir_all(&root).unwrap();
        let path = root.join("song.flac");
        let mut old_comments = Vec::new();
        push_field(&mut old_comments, b"vendor").unwrap();
        old_comments.extend_from_slice(&2u32.to_le_bytes());
        push_field(&mut old_comments, b"TITLE=Song").unwrap();
        push_field(&mut old_comments, b"lyrics=old").unwrap();
        let mut file = File::create(&path).unwrap();
        write_blocks(
            &mut file,
            &[
                Block {
                    kind: 0,
                    data: vec![0; 34],
                },
                Block {
                    kind: 4,
                    data: old_comments,
                },
            ],
        )
        .unwrap();
        file.write_all(b"audio data").unwrap();
        drop(file);

        write_lyrics(&path, "[00:01.00]new").unwrap();
        let mut file = File::open(&path).unwrap();
        let blocks = read_blocks(&mut file).unwrap();
        assert_eq!(blocks.len(), 2);
        let comments = &blocks[1].data;
        assert!(comments
            .windows(b"TITLE=Song".len())
            .any(|part| part == b"TITLE=Song"));
        assert!(comments
            .windows(b"LYRICS=[00:01.00]new".len())
            .any(|part| part == b"LYRICS=[00:01.00]new"));
        assert!(!comments
            .windows(b"lyrics=old".len())
            .any(|part| part == b"lyrics=old"));
        let mut audio = Vec::new();
        file.read_to_end(&mut audio).unwrap();
        assert_eq!(audio, b"audio data");
        fs::remove_dir_all(root).unwrap();
    }
}
