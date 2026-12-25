use std::collections::VecDeque;
use std::fs::File;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use super::{Result, StoreResult, connect, derived, message};
use crate::catalog::{display_rect, subjects::MEMBERS};
use crate::device::{CropRect, render_portrait};

const CACHE_ENTRIES: usize = 64;
const MAX_CACHED_JPEG: usize = 128 * 1024;

/// Recent encoded crops only, at most 8 MiB of JPEG data. Never retain decoded sources.
pub(crate) struct PortraitCache {
    recent: VecDeque<(Key, Vec<u8>)>,
}

#[derive(PartialEq)]
struct Key {
    id: String,
    source: PathBuf,
    source_modified: SystemTime,
    source_len: u64,
    crop: CropRect,
}

impl PortraitCache {
    pub(crate) const fn new() -> Self {
        Self {
            recent: VecDeque::new(),
        }
    }

    pub(crate) fn clear(&mut self) {
        self.recent.clear();
    }

    pub(crate) fn get(&mut self, db: &Path, id: &str) -> Result<Vec<u8>> {
        self.load(db, id).map_err(message)
    }

    fn load(&mut self, db: &Path, id: &str) -> StoreResult<Vec<u8>> {
        // Recheck the saved geometry and availability even for cache hits. Classification
        // can also change when the worker saves another region on the same photo.
        let (source, crop) = connect(db)?.query_row(
            &format!(
                "{MEMBERS} SELECT p.source,r.x,r.y,r.w,r.h,r.cat_head FROM members r
                 JOIN photos p ON p.id=r.photo_id WHERE r.id=?"
            ),
            [id],
            |r| Ok((r.get::<_, String>(0)?, display_rect(r)?)),
        )?;
        let source = derived(db, "sources", &source)?;
        let file = File::open(&source)?;
        let metadata = file.metadata()?;
        let key = Key {
            id: id.into(),
            source,
            source_modified: metadata.modified()?,
            source_len: metadata.len(),
            crop,
        };
        if let Some(i) = self.recent.iter().position(|(cached, _)| cached == &key)
            && let Some(entry) = self.recent.remove(i)
        {
            let jpeg = entry.1.clone();
            self.recent.push_front(entry);
            return Ok(jpeg);
        }
        let jpeg = render_portrait(file, crop)?;
        if jpeg.len() <= MAX_CACHED_JPEG {
            if self.recent.len() == CACHE_ENTRIES {
                self.recent.pop_back();
            }
            self.recent.push_front((key, jpeg.clone()));
        }
        Ok(jpeg)
    }
}

#[cfg(test)]
mod tests {
    use std::fs;

    use image::{Rgb, RgbImage};

    use super::*;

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

        let mut cache = PortraitCache::new();
        let left = cache.get(&db, "face")?;
        assert_eq!(cache.get(&db, "face")?, left);
        assert!(
            cache.get(&db, "photo").is_err(),
            "must use a saved region ID"
        );
        c.execute("UPDATE regions SET x=0.85 WHERE id='face'", [])?;
        let right = cache.get(&db, "face")?;
        assert_ne!(left, right);

        c.execute(
            "INSERT INTO regions(id,photo_id,kind,x,y,w,h,model)
             VALUES('cat','photo','cat',.1,.1,.8,.8,'pet')",
            [],
        )?;
        let body = cache.get(&db, "cat")?;
        c.execute(
            "UPDATE regions SET cat_head='[0.85,0.40,0.05,0.05]' WHERE id='cat'",
            [],
        )?;
        assert_eq!(cache.get(&db, "cat")?, right);
        c.execute("UPDATE regions SET cat_head='null' WHERE id='cat'", [])?;
        assert_eq!(cache.get(&db, "cat")?, body);

        c.execute_batch(
            "INSERT INTO regions(id,photo_id,kind,x,y,w,h,model)
             VALUES('nearby','photo','person',0.3,0.3,0.2,0.2,'yunet:test');",
        )?;
        assert!(cache.get(&db, "face").is_err(), "now a background face");
        c.execute("DELETE FROM regions WHERE id='nearby'", [])?;
        assert_eq!(cache.get(&db, "face")?, right);

        c.execute(
            "UPDATE regions SET model='yolox22-person:v3',w=.5,h=.6,x=0 WHERE id='face'",
            [],
        )?;
        assert!(cache.get(&db, "face").is_err(), "body without a face");
        c.execute("INSERT INTO labels VALUES ('face','Rose')", [])?;
        cache.get(&db, "face")?;
        c.execute("DELETE FROM labels", [])?;
        assert!(cache.get(&db, "face").is_err(), "no longer confirmed");
        c.execute("UPDATE regions SET model='yunet:test'", [])?;

        c.execute("UPDATE photos SET source=?", [outside])?;
        assert!(cache.get(&db, "face").is_err(), "outside sources directory");
        c.execute("UPDATE photos SET source=?,available=0", [source])?;
        assert!(cache.get(&db, "face").is_err(), "photo unavailable");
        c.execute_batch("UPDATE photos SET available=1; DELETE FROM regions;")?;
        assert!(cache.get(&db, "face").is_err(), "region deleted");
        Ok(())
    }
}
