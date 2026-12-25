WITH vectors AS NOT MATERIALIZED (
    SELECT r.*,
           -- A drawn box keeps its original geometry. Compare only current worker
           -- embeddings: 128 or 512 float32 values, depending on kind.
           CASE WHEN NOT r.background AND r.embedding IS NOT NULL THEN
                CASE WHEN r.model<>'manual' THEN r.model
                     WHEN typeof(r.embedding)='blob' AND (
                         (r.kind='person' AND r.manual_model='yunet23-sface21:v1' AND length(r.embedding)=512) OR
                         (r.kind='cat' AND r.manual_model='yolox22-pet-small-9dd4c91:v1' AND length(r.embedding)=2048)
                     ) THEN r.manual_model END
           END AS compatible_model
    FROM classified_regions r
), detections AS (
    SELECT r.id, r.kind, r.photo_id, r.x, r.y, r.w, r.h, r.cluster_id,
           r.background,
           CASE WHEN r.model<>'manual' OR l.region_id IS NOT NULL THEN r.compatible_model END AS recognition_model,
           r.model='manual' AS manual,
           r.model='manual' AND l.region_id IS NOT NULL AND r.manual_model IS NULL AS recognition_pending,
           r.model='manual' AND r.manual_conflict<>0 AS manual_conflict,
           r.model GLOB 'yolox22-person:*' AS body_only,
           r.kind='person' AND r.model GLOB 'yunet*' AS face,
           CASE WHEN r.kind='cat' AND r.model<>'manual' THEN r.cat_head END AS cat_head,
           p.available, p.excluded, coalesce(p.date_override,p.captured_at) AS captured_at,
           l.name AS label,
           -- A confirmation may have changed since the last worker pass.
           CASE WHEN r.suggested_name IS NOT NULL AND l.region_id IS NULL
                AND NOT r.background AND r.embedding IS NOT NULL
                AND r.model<>'manual' AND r.model NOT GLOB 'yolox22-person:*'
                AND p.available AND NOT p.excluded
                -- Count support once per name and photo. The conflict check below
                -- rejects any confirmation in the query photo.
                AND j.region_id IS NULL AND (r.suggested_name COLLATE NOCASE,r.kind,r.model) IN (
                    SELECT n.name,a.kind,a.compatible_model FROM labels n
                    JOIN vectors a ON a.id=n.region_id JOIN photos q ON q.id=a.photo_id
                    WHERE q.available AND NOT q.excluded AND a.compatible_model IS NOT NULL
                    GROUP BY n.name,a.kind,a.compatible_model HAVING count(DISTINCT a.photo_id)>=2
                ) AND NOT EXISTS (
                    SELECT 1 FROM classified_regions other LEFT JOIN labels n ON n.region_id=other.id
                    WHERE NOT other.background AND other.kind=r.kind AND other.id<>r.id
                      AND coalesce(n.name,other.suggested_name)=r.suggested_name COLLATE NOCASE
                      AND other.id IN (
                          SELECT id FROM regions WHERE photo_id=r.photo_id
                          UNION ALL
                          SELECT b.region_id FROM subject_separations a
                          JOIN subject_separations b ON a.decision=b.decision AND a.side<>b.side
                          WHERE a.region_id=r.id
                      )
                ) THEN r.suggested_name END AS suggestion
    FROM vectors r JOIN photos p ON p.id=r.photo_id
    LEFT JOIN labels l ON l.region_id=r.id
    LEFT JOIN rejections j ON j.region_id=r.id AND j.name=r.suggested_name
), appearances AS (
    -- Body geometry can help frame a photo, but is not a request to identify someone.
    -- Keep deliberate confirmations editable until the user removes the label.
    SELECT *, recognition_model IS NOT NULL AS recognizable,
           NOT background AND (NOT body_only OR label IS NOT NULL) AS labelable
    FROM detections WHERE available
), members AS (
    SELECT *, kind || ':' || coalesce('name:' || lower(coalesce(label,suggestion)),
                                      cluster_id, 'single:' || id) AS subject
    FROM appearances WHERE labelable
)
