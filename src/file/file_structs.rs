use core::fmt;
use std::{
    fmt::{Display, Formatter},
    fs,
    path::Path,
    time::SystemTime,
};

use camino::Utf8PathBuf;
use futures_util::StreamExt;
use jiff::Timestamp;
use mime::TEXT_CSV;
use serde::de::DeserializeOwned;
use tokio::fs::File;
use tokio::io::AsyncWriteExt;
use walkdir::WalkDir;

use crate::{
    command::{CommandReadError, OuchBinary},
    fetch::{detect_mime_from_slice, mime_is_jsonlike, mimetype_to_mime},
    file::{
        FileActions, FileCopyToError, FileDownloadError, FileMetaDataError,
        FileMoveToError, FilePathParseError, FileReadToStringError,
        FileReadToStructError, FileReadToStructsError, FileRemoveError,
        FileWriteDataError,
    },
    folder::{Folder, FolderActions},
};

#[derive(Debug, Clone)]
pub struct FluentFile {
    folder: Folder,
    name: String,
    ext: Option<String>,
}

impl FluentFile {
    /// Creates a new [`FluentFile`] in a [`Folder`], with a name and optional extension
    pub fn new(
        folder: impl Into<Folder>,
        name: impl AsRef<str>,
        ext: Option<impl AsRef<str>>,
    ) -> Self {
        FluentFile {
            folder: folder.into(),
            name: name.as_ref().to_string(),
            ext: ext.map(|item| item.as_ref().to_string()),
        }
    }

    /// Creates a new [`FluentFile`] in a [`Folder`], with a name and extension
    pub fn new_with_ext(
        folder: impl Into<Folder>,
        name: impl AsRef<str>,
        ext: impl AsRef<str>,
    ) -> Self {
        FluentFile::new(folder.into(), name.as_ref(), Some(ext.as_ref().to_string()))
    }

    /// Creates a new [`FluentFile`] in a [`Folder`], with a name and without an extension
    pub fn new_no_ext(folder: impl Into<Folder>, name: impl AsRef<str>) -> Self {
        FluentFile::new(folder.into(), name.as_ref(), None::<String>)
    }

    /// Tries to parse a path into a FluentFile
    ///
    /// Can fail if path was not UTF8, was missing a parent folder or missing a name
    pub fn parse_path(path: impl AsRef<Path>) -> Result<Self, FilePathParseError> {
        let provided_path = path.as_ref().to_path_buf();
        provided_path.to_str().ok_or(FilePathParseError::NotUTF8)?;

        let folder =
            provided_path
                .parent()
                .ok_or_else(|| FilePathParseError::MissingParent {
                    provided_path: provided_path.clone(),
                })?;

        let name = provided_path
            .file_stem()
            .ok_or_else(|| FilePathParseError::MissingName {
                provided_path: provided_path.clone(),
            })?
            .to_string_lossy()
            .to_string();

        let ext = provided_path
            .extension()
            .map(|ext| ext.to_string_lossy().to_string());

        Ok(Self {
            folder: folder.into(),
            name,
            ext,
        })
    }

    /// Gets the file extension
    pub fn ext(&self) -> Option<String> {
        self.ext.clone()
    }

    /// Gets the metadata for the file
    /// This is a similar to [`std::fs::metadata`] returning [`std::fs::Metadata`], except
    /// this method returns [`FileMetadata`] instead, which uses [`jiff::Timestamp`] instead
    /// of [`SystemTime`]
    pub fn metadata(&self) -> Result<FileMetadata, FileMetaDataError> {
        let metadata =
            self.utf8_path_buf()
                .metadata()
                .map_err(|io_error| FileMetaDataError {
                    path: self.utf8_path_buf(),
                    io_error,
                })?;

        let modified_systime = metadata.modified().unwrap_or_else(|cause| {
            panic!("File {self} has MetaData but could not access modified time due to IO Error: {cause:#?}.");
        });

        let modified =
            file_system_time_to_timestamp(self.to_string(), "modified", modified_systime)
                .unwrap_or_else(|| panic!("File at '{self}' must have modified time!"));

        let accessed_systime = metadata.accessed().unwrap_or_else(|cause| {
            panic!("File {self} has MetaData but could not access accessed time due to IO Error: {cause:#?}.");
        });

        let accessed =
            file_system_time_to_timestamp(self.to_string(), "accessed", accessed_systime);

        let created_systime = metadata.created().unwrap_or_else(|cause| {
            panic!("File {self} has MetaData but could not access created time due to IO Error: {cause:#?}.");
        });

        let created =
            file_system_time_to_timestamp(self.to_string(), "created", created_systime);

        Ok(FileMetadata {
            accessed,
            bytes: metadata.len(),
            created,
            modified,
        })
    }

    /// Writes data (String or bytes or anything that can be converted to bytes) to this file
    /// Before writing, ensures the file's folder exists
    pub fn write_data(&self, data: impl AsRef<[u8]>) -> Result<(), FileWriteDataError> {
        self.parent().ensure_exists();
        fs::write(self.utf8_path_buf(), data).map_err(|io_error| FileWriteDataError {
            path: self.utf8_path_buf(),
            io_error,
        })
    }

    /// Reads file to string
    pub fn read_to_string(&self) -> Result<String, FileReadToStringError> {
        fs::read_to_string(self.utf8_path_buf()).map_err(|io_error| {
            FileReadToStringError {
                path: self.utf8_path_buf(),
                io_error,
            }
        })
    }

    /// Reads file into vec, then tries to parse it into a struct
    pub fn read_to_struct<T: DeserializeOwned>(
        &self,
    ) -> Result<T, FileReadToStructError> {
        let file_bytes = fs::read(self.utf8_path_buf()).map_err(|io_error| {
            FileReadToStructError::ReadToVec {
                path: self.utf8_path_buf(),
                io_error,
            }
        })?;

        let mime = detect_mime_from_slice(&file_bytes);
        if mime_is_jsonlike(&mime) {
            return serde_json::from_slice(&file_bytes).map_err(|serde_json_error| {
                FileReadToStructError::ParseJson {
                    path: self.utf8_path_buf(),
                    serde_json_error,
                }
            });
        }

        Err(FileReadToStructError::UnsupportedFormat {
            path: self.utf8_path_buf(),
            mime,
        })
    }

    /// Tries to read file into Iterator of structs
    pub fn read_to_structs<T: DeserializeOwned>(
        &self,
    ) -> Result<
        impl Iterator<Item = Result<T, FileReadToStructsError>>,
        FileReadToStructsError,
    > {
        let mimetype =
            mimetype_detector::detect_file(self.utf8_path_buf()).map_err(|io_error| {
                FileReadToStructsError::CouldNotDetectMime {
                    path: self.utf8_path_buf(),
                    io_error,
                }
            })?;
        let mime = mimetype_to_mime(mimetype);

        if mime == TEXT_CSV {
            let rdr =
                csv::Reader::from_path(self.utf8_path_buf()).map_err(|csv_error| {
                    FileReadToStructsError::ReadCSVFile {
                        path: self.utf8_path_buf(),
                        csv_error,
                    }
                })?;
            return Ok(rdr.into_deserialize::<T>().enumerate().map(
                |(row_index, item)| match item {
                    Ok(valid_item) => Ok(valid_item),
                    Err(csv_error) => Err(FileReadToStructsError::ReadCSVRecord {
                        path: self.utf8_path_buf(),
                        row_index,
                        csv_error,
                    }),
                },
            ));
        }

        Err(FileReadToStructsError::UnsupportedFormat {
            path: self.utf8_path_buf(),
            mime,
        })
    }

    /// Decompress an archive using [ouch](https://github.com/ouch-org/ouch) into the specified
    /// destination folder
    ///
    /// Will skip decompressing if the destination folder already exists
    pub fn archive_decompress(
        &self,
        ouch_binary: OuchBinary,
        destination_folder: impl Into<Folder>,
    ) -> Result<Folder, CommandReadError> {
        let destination_folder = destination_folder.into();
        ouch_binary
            .clone()
            .add_args(["--no", "--dir", destination_folder.to_string().as_str()])
            .read()
            .map(|_| destination_folder)
    }

    /// Downloads a file from the provided url
    ///
    /// Skips downloading if the file already exists
    ///
    /// Returns true if the file was actually downloaded, or false if already existed
    pub async fn download(
        &self,
        url: impl AsRef<str>,
    ) -> Result<bool, FileDownloadError> {
        let url = url.as_ref();
        if self.exists() {
            return Ok(false);
        }

        let handle_io_err = |io_error| FileDownloadError::WriteToFile {
            download_url: url.to_string(),
            path: self.utf8_path_buf(),
            io_error,
        };

        let handle_reqwest_err = |reqwest_error| FileDownloadError::Reqwest {
            download_url: url.to_string(),
            path: self.utf8_path_buf(),
            reqwest_error,
        };

        let mut file = File::create(self.utf8_path_buf())
            .await
            .map_err(handle_io_err)?;

        let resp = reqwest::get(url)
            .await
            .map_err(handle_reqwest_err)?
            .error_for_status()
            .map_err(handle_reqwest_err)?;

        let mut stream = resp.bytes_stream();

        while let Some(chunk) = stream.next().await {
            let bytes = chunk.map_err(handle_reqwest_err)?;
            file.write_all(&bytes).await.map_err(handle_io_err)?;
        }

        file.flush().await.map_err(handle_io_err)?;

        Ok(true)
    }
}

impl Display for FluentFile {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        write!(f, "{}/{}", self.folder, self.name_ext())
    }
}

impl FileActions<FluentFile> for FluentFile {
    fn name(&self) -> String {
        self.name.clone()
    }

    fn name_ext(&self) -> String {
        match &self.ext {
            Some(ext) => format!("{}.{}", self.name, ext),
            None => self.name.clone(),
        }
    }

    fn parent(&self) -> Folder {
        self.folder.clone()
    }

    fn utf8_path_buf(&self) -> Utf8PathBuf {
        self.folder.utf8_path_buf().join(self.name_ext())
    }

    fn exists(&self) -> bool {
        self.utf8_path_buf().exists()
    }

    fn with_name(&self, other_name: impl AsRef<str>) -> Self {
        FluentFile::new(self.folder.clone(), other_name.as_ref(), self.ext.clone())
    }

    fn with_folder(&self, folder: impl Into<Folder>) -> Self {
        FluentFile::new(folder.into(), self.name.clone(), self.ext.clone())
    }

    fn find_all(folder: impl Into<Folder>) -> impl Iterator<Item = FluentFile> {
        WalkDir::new(folder.into().utf8_path_buf())
            .sort_by_file_name()
            .into_iter()
            .filter_map(|dir_entry| {
                let dir_ent = dir_entry.ok()?;
                if !dir_ent.file_type().is_file() {
                    return None;
                }
                let path = dir_ent.path();

                let folder = path.parent()?.to_str()?;
                let name = path.file_stem()?.to_str()?;
                let mut ext = None;
                if let Some(os_str) = path.extension() {
                    ext = Some(os_str.to_str()?);
                }
                Some(FluentFile::new(folder, name, ext))
            })
    }

    fn copy_to(&self, to: &Self) -> Result<Self, FileCopyToError> {
        to.parent().ensure_exists();
        fs::copy(self.utf8_path_buf(), to.utf8_path_buf())
            .map(|_| to.clone())
            .map_err(|io_error| FileCopyToError {
                from: self.utf8_path_buf(),
                to: to.utf8_path_buf(),
                io_error,
            })
    }
    fn move_to(&self, to: &FluentFile) -> Result<FluentFile, FileMoveToError> {
        to.parent().ensure_exists();
        fs::rename(self.utf8_path_buf(), to.utf8_path_buf())
            .map(|_| to.clone())
            .map_err(|io_error| FileMoveToError {
                from: self.utf8_path_buf(),
                to: to.utf8_path_buf(),
                io_error,
            })
    }

    fn remove(self) -> Result<(), FileRemoveError> {
        fs::remove_file(self.utf8_path_buf()).map_err(|io_error| FileRemoveError {
            path: self.utf8_path_buf(),
            io_error,
        })
    }
}

#[derive(Debug)]
pub struct FileMetadata {
    pub accessed: Option<Timestamp>,
    pub bytes: u64,
    pub created: Option<Timestamp>,
    pub modified: Timestamp,
}

fn file_system_time_to_timestamp(
    path: impl AsRef<str>,
    label: &str,
    sys_time: SystemTime,
) -> Option<Timestamp> {
    let nanos_offset_from_epoch = sys_time
        .duration_since(SystemTime::UNIX_EPOCH)
        .map(|dur| dur.as_nanos() as i128)
        // If have an error, then the SystemTime was before UNIX_EPOCH
        // Flip the duration nanos to be negative to indicate this
        .unwrap_or_else(|sys_time_err| -(sys_time_err.duration().as_nanos() as i128));
    if nanos_offset_from_epoch == 0 {
        return None;
    }

    Some(Timestamp::from_nanosecond(nanos_offset_from_epoch).unwrap_or_else(|jiff_err| {
        let path = path.as_ref();
        let before_after = if nanos_offset_from_epoch.is_negative() {
            "before"
        } else {
            "after"
        };
        eprintln!(
            "File {path} had {label} SystemTime of {nanos_offset_from_epoch} nanos {before_after} unix epoch",
        );
        let jiff_err_type = if jiff_err.is_range() {
            "Range"
        } else if jiff_err.is_invalid_parameter() {
            "Invalid Parameter"
        } else {
            "Crate Feature"
        };
        eprintln!(" Caused jiff {} Error {:?} ", jiff_err_type, jiff_err);
        let ts_min = Timestamp::MIN.as_nanosecond();
        let ts_max = Timestamp::MAX.as_nanosecond();
        if nanos_offset_from_epoch < ts_min {
            eprintln!("  This value was less than jiff::Timestamp::MIN");
            eprintln!("    As Date:  -009999-01-02");
            eprintln!("    As Nanos: {ts_min}");
        }
        if nanos_offset_from_epoch > ts_max {
            eprintln!("  This value was greater than jiff::Timestamp::MAX");
            eprintln!("    As Date:  9999-12-30");
            eprintln!("    As Nanos: {ts_max}");
        }
        panic!("Must be able to convert a SystemTime into a Timestamp");
    }))
}
