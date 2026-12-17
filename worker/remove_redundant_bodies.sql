-- The migration checks the catalog. A later face rescan checks just its own photo.
DELETE FROM regions WHERE id IN (
    SELECT b.id FROM classified_regions b JOIN photos p ON p.id=b.photo_id
    WHERE (?1 IS NULL OR b.photo_id=?1) AND p.available AND NOT p.excluded AND p.model<>''
      AND b.kind='person' AND b.model='yolox22-person:v3' AND b.id GLOB 'worker:*'
      AND NOT b.background AND b.embedding IS NULL AND b.cluster_id IS NULL
      AND b.manual_model IS NULL AND NOT b.manual_conflict AND b.suggested_name IS NULL
      AND NOT EXISTS (SELECT 1 FROM labels WHERE region_id=b.id)
      AND NOT EXISTS (SELECT 1 FROM rejections WHERE region_id=b.id)
      AND NOT EXISTS (SELECT 1 FROM subject_separations WHERE region_id=b.id)
      AND NOT EXISTS (SELECT 1 FROM subject_matches WHERE region_id=b.id)
      -- Match the face-center test used for body fallback on upload. A drawing
      -- or a small background face alone must not retire a foreground body.
      AND EXISTS (
          SELECT 1 FROM classified_regions f
          WHERE f.photo_id=b.photo_id AND f.kind='person' AND NOT f.background
            AND f.model IN ('yunet23:v4','yunet23-sface21:v1')
            AND f.x+f.w/2 BETWEEN b.x AND b.x+b.w
            AND f.y+f.h/2 BETWEEN b.y AND b.y+b.h
      )
);
