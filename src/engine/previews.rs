use std::collections::VecDeque;
use std::fs::File;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use super::{Result, StoreResult, connect, derived, message};
use crate::catalog::{display_rect, subjects::MEMBERS};
use crate::device::{CropRect, enhanced_thumbnail, render_portrait};

const CACHE_ENTRIES: usize = 64;
const MAX_CACHED_JPEG: usize = 128 * 1024;

pub(crate) enum Preview {
    Portrait,
    Enhanced,
}

/// Recent encoded previews only, at most 8 MiB of JPEG data. Never retain decoded sources.
pub(crate) struct PreviewCache {
    recent: VecDeque<(Key, Vec<u8>)>,
}

#[derive(PartialEq)]
struct Key {
    source: FileStamp,
    view: View,
}

#[derive(PartialEq)]
enum View {
    Portrait(CropRect),
    Enhanced(FileStamp),
}

#[derive(PartialEq)]
struct FileStamp {
    path: PathBuf,
    modified: SystemTime,
    len: u64,
}

impl PreviewCache {
    pub(crate) const fn new() -> Self {
        Self {
            recent: VecDeque::new(),
        }
    }

    pub(crate) fn clear(&mut self) {
        self.recent.clear();
    }

    pub(crate) fn get(&mut self, db: &Path, id: &str, preview: Preview) -> Result<Vec<u8>> {
        self.load(db, id, preview).map_err(message)
    }

    fn load(&mut self, db: &Path, id: &str, preview: Preview) -> StoreResult<Vec<u8>> {
        // Recheck catalog eligibility and input files even on cache hits.
        let key = Key::lookup(db, id, preview)?;
        if let Some(i) = self.recent.iter().position(|(cached, _)| cached == &key)
            && let Some(entry) = self.recent.remove(i)
        {
            let jpeg = entry.1.clone();
            self.recent.push_front(entry);
            return Ok(jpeg);
        }
        let file = File::open(&key.source.path)?;
        let jpeg = match &key.view {
            View::Portrait(crop) => render_portrait(file, *crop)?,
            View::Enhanced(thumb) => enhanced_thumbnail(file, &thumb.path)?,
        };
        if jpeg.len() <= MAX_CACHED_JPEG {
            if self.recent.len() == CACHE_ENTRIES {
                self.recent.pop_back();
            }
            self.recent.push_front((key, jpeg.clone()));
        }
        Ok(jpeg)
    }
}

impl Key {
    fn lookup(db: &Path, id: &str, preview: Preview) -> StoreResult<Self> {
        let c = connect(db)?;
        let (source, view) = match preview {
            Preview::Portrait => c.query_row(
                &format!(
                    "{MEMBERS} SELECT p.source,r.x,r.y,r.w,r.h,r.cat_head FROM members r
                     JOIN photos p ON p.id=r.photo_id WHERE r.id=?"
                ),
                [id],
                |r| Ok((r.get::<_, String>(0)?, View::Portrait(display_rect(r)?))),
            )?,
            Preview::Enhanced => {
                let (source, thumb): (String, String) = c.query_row(
                    "SELECT source,thumb FROM photos WHERE id=? AND available",
                    [id],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )?;
                (
                    source,
                    View::Enhanced(FileStamp::lookup(db, "thumbs", &thumb)?),
                )
            }
        };
        Ok(Self {
            source: FileStamp::lookup(db, "sources", &source)?,
            view,
        })
    }
}

impl FileStamp {
    fn lookup(db: &Path, folder: &str, file: &str) -> StoreResult<Self> {
        let path = derived(db, folder, file)?;
        let metadata = path.metadata()?;
        Ok(Self {
            path,
            modified: metadata.modified()?,
            len: metadata.len(),
        })
    }
}

#[cfg(test)]
mod tests {
    use std::fs;

    use image::{Rgb, RgbImage};

    use super::*;

    #[test]
    fn enhanced_preview_uses_the_source_even_when_the_thumbnail_crosses_the_threshold()
    -> StoreResult<()> {
        let data = tempfile::tempdir()?;
        let db = data.path().join("stillroom.sqlite3");
        super::super::init(&db)?;
        let source = data.path().join("sources/photo.jpg");
        let thumb = data.path().join("thumbs/photo.jpg");
        fs::create_dir(data.path().join("sources"))?;
        fs::create_dir(data.path().join("thumbs"))?;
        RgbImage::from_pixel(96, 64, Rgb([101; 3])).save(&source)?;
        RgbImage::from_pixel(48, 32, Rgb([102; 3])).save(&thumb)?;
        connect(&db)?.execute(
            "INSERT INTO photos(id,width,height,source,thumb) VALUES('photo',96,64,?,?)",
            [
                source.to_str().ok_or("source")?,
                thumb.to_str().ok_or("thumb")?,
            ],
        )?;
        let mut cache = PreviewCache::new();
        let mut preview = || cache.get(&db, "photo", Preview::Enhanced);
        let plain = fs::read(&thumb)?;
        let enhanced = image::load_from_memory(&preview()?)?.into_rgb8();
        assert_eq!(enhanced.dimensions(), (48, 32));
        assert!(enhanced[(12, 12)][0].abs_diff(111) <= 1);
        assert_eq!(fs::read(&thumb)?, plain);

        // Neither the enhancement decision nor the cached pixels survive a replaced input.
        fs::copy(&thumb, &source)?;
        assert_eq!(preview()?, plain);
        fs::remove_file(&thumb)?;
        assert!(preview().is_err());
        Ok(())
    }

    #[test]
    fn cached_portrait_respects_catalog_changes_and_source_boundaries() -> StoreResult<()> {
        let data = tempfile::tempdir()?;
        let db = data.path().join("stillroom.sqlite3");
        super::super::init(&db)?;
        let c = connect(&db)?;
        let dir = data.path().join("sources");
        fs::create_dir(&dir)?;
        let source = dir.join("source.jpg");
        RgbImage::from_fn(600, 400, |x, _| {
            if x < 300 {
                Rgb([200, 30, 30])
            } else {
                Rgb([30, 60, 200])
            }
        })
        .save(&source)?;
        let outside = data.path().join("outside.jpg");
        fs::copy(&source, &outside)?;
        let source = source.to_str().ok_or("invalid source path")?;
        let outside = outside.to_str().ok_or("invalid outside path")?;
        c.execute(
            "INSERT INTO photos(id,width,height,source,thumb) VALUES('photo',3000,2000,?,'')",
            [source],
        )?;
        c.execute_batch(
            "INSERT INTO regions(id,photo_id,kind,x,y,w,h,model)
             VALUES('face','photo','person',0.10,0.40,0.05,0.05,'yunet:test');",
        )?;

        let mut cache = PreviewCache::new();
        let mut portrait = |id: &str| cache.get(&db, id, Preview::Portrait);
        let left = portrait("face")?;
        assert_eq!(portrait("face")?, left);
        assert!(portrait("photo").is_err(), "must use a saved region ID");
        c.execute("UPDATE regions SET x=0.85 WHERE id='face'", [])?;
        let right = portrait("face")?;
        assert_ne!(left, right);

        c.execute(
            "INSERT INTO regions(id,photo_id,kind,x,y,w,h,model)
             VALUES('cat','photo','cat',.1,.1,.8,.8,'pet')",
            [],
        )?;
        let body = portrait("cat")?;
        c.execute(
            "UPDATE regions SET cat_head='[0.85,0.40,0.05,0.05]' WHERE id='cat'",
            [],
        )?;
        assert_eq!(portrait("cat")?, right);
        c.execute("UPDATE regions SET cat_head='null' WHERE id='cat'", [])?;
        assert_eq!(portrait("cat")?, body);

        c.execute_batch(
            "INSERT INTO regions(id,photo_id,kind,x,y,w,h,model)
             VALUES('nearby','photo','person',0.3,0.3,0.2,0.2,'yunet:test');",
        )?;
        assert!(portrait("face").is_err(), "now a background face");
        c.execute("DELETE FROM regions WHERE id='nearby'", [])?;
        assert_eq!(portrait("face")?, right);

        c.execute(
            "UPDATE regions SET model='yolox22-person:v3',w=.5,h=.6,x=0 WHERE id='face'",
            [],
        )?;
        assert!(portrait("face").is_err(), "body without a face");
        c.execute("INSERT INTO labels VALUES ('face','Rose')", [])?;
        portrait("face")?;
        c.execute("DELETE FROM labels", [])?;
        assert!(portrait("face").is_err(), "no longer confirmed");
        c.execute("UPDATE regions SET model='yunet:test'", [])?;

        c.execute("UPDATE photos SET source=?", [outside])?;
        assert!(portrait("face").is_err(), "outside sources directory");
        c.execute("UPDATE photos SET source=?,available=0", [source])?;
        assert!(portrait("face").is_err(), "photo unavailable");
        c.execute_batch("UPDATE photos SET available=1; DELETE FROM regions;")?;
        assert!(portrait("face").is_err(), "region deleted");
        Ok(())
    }
}
