use std::fs::{self, File};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::Command;

use calamine::{open_workbook_auto, Reader};

use crate::error::AppError;
use crate::store::{DocumentRow, Store};
use crate::workspace::Workarea;

const MAX_UPLOAD_BYTES: u64 = 50 * 1024 * 1024;
const MAX_PLAIN_BYTES: u64 = 2 * 1024 * 1024;
const MAX_EXTRACTED_CHARS: usize = 300_000;

const PLAIN_FORMATS: &[&str] = &[
    "txt", "md", "markdown", "csv", "tsv", "json", "xml", "html", "htm", "yaml", "yml", "log",
];
const IMAGE_FORMATS: &[&str] = &[
    "png", "jpg", "jpeg", "webp", "bmp", "tif", "tiff", "gif", "heic",
];
const SPREADSHEET_FORMATS: &[&str] = &["xlsx", "xlsm", "xlsb", "xls", "ods"];

fn safe_filename(input: &str) -> String {
    let cleaned: String = input
        .chars()
        .map(|ch| {
            if ch.is_alphanumeric() || matches!(ch, '.' | '-' | '_' | ' ') {
                ch
            } else {
                '_'
            }
        })
        .take(90)
        .collect();
    let trimmed = cleaned.trim_matches(['.', ' ', '_']);
    if trimmed.is_empty() {
        "file".into()
    } else {
        trimmed.to_string()
    }
}

fn truncate_text(text: &str) -> String {
    let mut out: String = text.trim().chars().take(MAX_EXTRACTED_CHARS).collect();
    if text.trim().chars().count() > MAX_EXTRACTED_CHARS {
        out.push_str("\n\n[Текст сокращён: показана только начальная часть документа.]");
    }
    out
}

fn run_tool(name: &str, args: &[String]) -> Result<String, String> {
    let candidates = [
        PathBuf::from(name),
        PathBuf::from("/opt/homebrew/bin").join(name),
        PathBuf::from("/usr/local/bin").join(name),
        PathBuf::from("/usr/bin").join(name),
    ];
    let mut last_error = String::new();
    for candidate in candidates {
        match Command::new(&candidate).args(args).output() {
            Ok(output) if output.status.success() => {
                return Ok(String::from_utf8_lossy(&output.stdout).to_string());
            }
            Ok(output) => {
                last_error = String::from_utf8_lossy(&output.stderr).trim().to_string();
            }
            Err(error) => {
                last_error = error.to_string();
            }
        }
    }
    Err(last_error)
}

fn read_plain(path: &Path) -> Result<String, String> {
    let mut file = File::open(path).map_err(|e| e.to_string())?;
    let mut bytes = Vec::new();
    file.by_ref()
        .take(MAX_PLAIN_BYTES)
        .read_to_end(&mut bytes)
        .map_err(|e| e.to_string())?;
    Ok(String::from_utf8_lossy(&bytes)
        .trim_start_matches('\u{feff}')
        .to_string())
}

fn extract_pdf(path: &Path) -> String {
    if let Ok(text) = pdf_extract::extract_text(path) {
        if !text.trim().is_empty() {
            return text;
        }
    }
    let args = vec![
        path.to_string_lossy().to_string(),
        "-".to_string(),
        "-layout".to_string(),
    ];
    match run_tool("pdftotext", &args) {
        Ok(text) if !text.trim().is_empty() => text,
        Ok(_) => "В PDF не найден текстовый слой (возможно, скан или только изображения).".into(),
        Err(error) => format!("Не удалось извлечь текст из PDF: {error}"),
    }
}

fn extract_docx(path: &Path) -> Result<String, String> {
    let file = File::open(path).map_err(|e| e.to_string())?;
    let mut archive = zip::ZipArchive::new(file).map_err(|e| e.to_string())?;
    let mut xml = String::new();
    archive
        .by_name("word/document.xml")
        .map_err(|e| e.to_string())?
        .read_to_string(&mut xml)
        .map_err(|e| e.to_string())?;
    let document = roxmltree::Document::parse(&xml).map_err(|e| e.to_string())?;
    let mut out = String::new();
    for node in document.descendants().filter(|node| node.is_element()) {
        match node.tag_name().name() {
            "p" => out.push('\n'),
            "t" => {
                if let Some(text) = node.text() {
                    out.push_str(text);
                }
            }
            "tab" => out.push('\t'),
            "br" => out.push('\n'),
            _ => {}
        }
    }
    Ok(out)
}

fn extract_odt(path: &Path) -> Result<String, String> {
    let file = File::open(path).map_err(|e| e.to_string())?;
    let mut archive = zip::ZipArchive::new(file).map_err(|e| e.to_string())?;
    let mut xml = String::new();
    archive
        .by_name("content.xml")
        .map_err(|e| e.to_string())?
        .read_to_string(&mut xml)
        .map_err(|e| e.to_string())?;
    let document = roxmltree::Document::parse(&xml).map_err(|e| e.to_string())?;
    let mut out = String::new();
    for node in document.descendants() {
        if node.is_text() {
            if let Some(text) = node.text() {
                out.push_str(text);
            }
        } else if node.is_element() && matches!(node.tag_name().name(), "p" | "h") {
            out.push('\n');
        }
    }
    Ok(out)
}

fn extract_spreadsheet(path: &Path) -> Result<String, String> {
    let mut workbook = open_workbook_auto(path).map_err(|e| e.to_string())?;
    let names = workbook.sheet_names();
    let mut out = String::new();
    for name in names {
        out.push_str(&format!("## Лист: {name}\n"));
        let range = workbook.worksheet_range(&name).map_err(|e| e.to_string())?;
        for row in range.rows() {
            let cells: Vec<String> = row
                .iter()
                .map(|cell| match cell {
                    calamine::Data::Empty => String::new(),
                    other => other.to_string(),
                })
                .collect();
            if cells.iter().all(|cell| cell.trim().is_empty()) {
                continue;
            }
            out.push_str(&cells.join("\t"));
            out.push('\n');
            if out.chars().count() > MAX_EXTRACTED_CHARS {
                return Ok(out);
            }
        }
        out.push('\n');
    }
    Ok(out)
}

fn extract_legacy_office(path: &Path, format: &str) -> String {
    let path_arg = path.to_string_lossy().to_string();
    if let Ok(text) = run_tool(
        "textutil",
        &[
            "-convert".into(),
            "txt".into(),
            "-stdout".into(),
            path_arg.clone(),
        ],
    ) {
        if !text.trim().is_empty() {
            return text;
        }
    }
    let candidates: &[&str] = if format == "doc" {
        &["antiword", "catdoc"]
    } else {
        &["catdoc"]
    };
    for tool in candidates {
        if let Ok(text) = run_tool(tool, std::slice::from_ref(&path_arg)) {
            if !text.trim().is_empty() {
                return text;
            }
        }
    }
    format!("Не удалось извлечь текст из файла .{format}: нужен конвертер DOC/RTF (textutil, antiword или catdoc).")
}

fn extract_image(path: &Path) -> String {
    let path_arg = path.to_string_lossy().to_string();
    for args in [
        vec![
            path_arg.clone(),
            "stdout".into(),
            "-l".into(),
            "rus+eng".into(),
        ],
        vec![path_arg.clone(), "stdout".into()],
    ] {
        match run_tool("tesseract", &args) {
            Ok(text) if !text.trim().is_empty() => return text,
            Ok(_) => return "На изображении не распознан текст.".into(),
            Err(_) => continue,
        }
    }
    "Изображение сохранено, но OCR недоступен: не найден tesseract. Попроси пользователя описать содержимое или прислать текст.".into()
}

pub fn extract_text(path: &Path, format: &str) -> String {
    let result = if PLAIN_FORMATS.contains(&format) {
        read_plain(path)
    } else if format == "pdf" {
        return truncate_text(&extract_pdf(path));
    } else if format == "docx" {
        extract_docx(path).or_else(|_| Ok::<String, String>(extract_legacy_office(path, format)))
    } else if format == "odt" {
        extract_odt(path).or_else(|_| Ok::<String, String>(extract_legacy_office(path, format)))
    } else if SPREADSHEET_FORMATS.contains(&format) {
        extract_spreadsheet(path)
    } else if matches!(format, "doc" | "rtf") {
        Ok(extract_legacy_office(path, format))
    } else if IMAGE_FORMATS.contains(&format) {
        Ok(extract_image(path))
    } else {
        read_plain(path).map_err(|e| format!("Формат .{format} не поддерживается для разбора: {e}"))
    };
    let text = match result {
        Ok(text) if !text.trim().is_empty() => text,
        Ok(_) => {
            "Текст в документе не найден (файл пустой или состоит только из изображений).".into()
        }
        Err(error) => format!("Не удалось разобрать документ .{format}: {error}"),
    };
    truncate_text(&text)
}

fn upload_document_inner(
    workarea: &Workarea,
    store: &Store,
    session_id: i64,
    source: &str,
) -> Result<DocumentRow, AppError> {
    store.get_session(session_id)?;
    let source_path = PathBuf::from(source.trim());
    let metadata = fs::metadata(&source_path)
        .map_err(|_| AppError::State("выбранный файл не найден или недоступен".into()))?;
    if !metadata.is_file() {
        return Err(AppError::State("можно прикрепить только файл".into()));
    }
    if metadata.len() == 0 {
        return Err(AppError::State("файл пустой".into()));
    }
    if metadata.len() > MAX_UPLOAD_BYTES {
        return Err(AppError::State("файл слишком большой: лимит 50 МБ".into()));
    }
    let original_name = source_path
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("file")
        .to_string();
    let format = source_path
        .extension()
        .and_then(|ext| ext.to_str())
        .unwrap_or("bin")
        .to_ascii_lowercase();
    let dir = workarea.session_dir(session_id).join("attachments");
    fs::create_dir_all(&dir)?;
    let stamp = time::OffsetDateTime::now_utc().unix_timestamp_nanos();
    let destination = dir.join(format!("{stamp}-{}", safe_filename(&original_name)));
    fs::copy(&source_path, &destination)?;
    let text = extract_text(&destination, &format);
    let doc = match store.add_uploaded_document(
        session_id,
        &format,
        &original_name,
        &destination.to_string_lossy(),
        &text,
    ) {
        Ok(doc) => doc,
        Err(error) => {
            let _ = fs::remove_file(&destination);
            return Err(error);
        }
    };
    let _ = store.log_action(
        "user",
        "document_upload",
        &format!("document:{}", doc.id),
        &format,
    );
    Ok(doc)
}

pub fn upload_document(
    workarea: &Workarea,
    store: &Store,
    session_id: i64,
    source: &str,
) -> Result<DocumentRow, AppError> {
    upload_document_inner(workarea, store, session_id, source)
}

pub fn text_slice(text: &str, offset: usize, limit: usize) -> (String, bool) {
    let mut chars = text.chars().skip(offset);
    let slice: String = chars.by_ref().take(limit).collect();
    let has_more = chars.next().is_some();
    (slice, has_more)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn plain_text_and_slice_work() {
        let dir = std::env::temp_dir().join(format!("seo-s-docs-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let file = dir.join("report.csv");
        fs::write(&file, "url;status\n/;200\n").unwrap();
        let text = extract_text(&file, "csv");
        assert!(text.contains("url;status"));
        let (part, more) = text_slice("абвгд", 1, 2);
        assert_eq!(part, "бв");
        assert!(more);
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn upload_copies_file_and_stores_extracted_text() {
        let stamp = time::OffsetDateTime::now_utc().unix_timestamp_nanos();
        let dir = std::env::temp_dir().join(format!("seo-s-upload-test-{stamp}"));
        fs::create_dir_all(&dir).unwrap();
        let workarea = Workarea::at(dir.join("workarea"));
        workarea.ensure().unwrap();
        let store = Store::open(&workarea.db_path(), &workarea.backups_dir()).unwrap();
        let session = store
            .create_session("example.com", "example.com", "https://example.com")
            .unwrap();
        let source = dir.join("готовый аудит.txt");
        fs::write(&source, "Проблема: пустые title").unwrap();
        let doc =
            upload_document(&workarea, &store, session.id, &source.to_string_lossy()).unwrap();
        assert_eq!(doc.kind, "upload");
        assert!(std::path::Path::new(&doc.path).is_file());
        let text = store.get_document_text(doc.id).unwrap().unwrap();
        assert!(text.contains("пустые title"));
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn docx_text_is_extracted() {
        use std::io::Write;
        let dir = std::env::temp_dir().join(format!(
            "seo-s-docx-test-{}-{}",
            std::process::id(),
            time::OffsetDateTime::now_utc().unix_timestamp_nanos()
        ));
        fs::create_dir_all(&dir).unwrap();
        let file = dir.join("audit.docx");
        let mut zip = zip::ZipWriter::new(File::create(&file).unwrap());
        zip.start_file(
            "word/document.xml",
            zip::write::SimpleFileOptions::default(),
        )
        .unwrap();
        let xml = r#"<?xml version="1.0"?><w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body><w:p><w:r><w:t>SEO-аудит</w:t></w:r></w:p></w:body></w:document>"#;
        zip.write_all(xml.as_bytes()).unwrap();
        zip.finish().unwrap();
        let text = extract_text(&file, "docx");
        assert!(text.contains("SEO-аудит"), "{text}");
        let _ = fs::remove_dir_all(dir);
    }
}
