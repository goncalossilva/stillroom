WITH detections AS (
    SELECT r.id, r.kind, r.photo_id, r.x, r.y, r.w, r.h, r.cluster_id,
           r.background, NOT r.background AND r.embedding IS NOT NULL AS recognizable,
           r.model='manual' AS manual,
           r.model GLOB 'yolox22-person:*' AS body_only,
           r.kind='person' AND r.model GLOB 'yunet*' AS face, r.cat_head,
           p.available, p.excluded, coalesce(p.date_override,p.captured_at) AS captured_at,
           l.name AS label,
           -- A confirmation may have changed since the last worker pass.
           CASE WHEN r.suggested_name IS NOT NULL AND NOT r.background AND l.name IS NULL
                AND r.embedding IS NOT NULL AND r.model NOT GLOB 'yolox22-person:*'
                AND p.available AND NOT p.excluded
                -- Count support once per name, not once per suggestion. The conflict
                -- check below rejects any confirmation in the query photo.
                AND j.region_id IS NULL AND (r.suggested_name COLLATE NOCASE,r.kind,r.model) IN (
                    SELECT n.name,a.kind,a.model FROM labels n
                    JOIN classified_regions a ON a.id=n.region_id JOIN photos q ON q.id=a.photo_id
                    WHERE q.available AND NOT q.excluded AND NOT a.background AND a.embedding IS NOT NULL
                    GROUP BY n.name,a.kind,a.model HAVING count(DISTINCT a.photo_id)>=2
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
    FROM classified_regions r JOIN photos p ON p.id=r.photo_id
    LEFT JOIN labels l ON l.region_id=r.id
    LEFT JOIN rejections j ON j.region_id=r.id AND j.name=r.suggested_name
), appearances AS (
    -- Body geometry can help frame a photo, but is not a request to identify someone.
    -- Keep deliberate confirmations editable until the user removes the label.
    SELECT *, NOT background AND (NOT body_only OR label IS NOT NULL) AS labelable
    FROM detections WHERE available
), members AS (
    SELECT *, kind || ':' || coalesce('name:' || lower(coalesce(label,suggestion)),
                                      cluster_id, 'single:' || id) AS subject
    FROM appearances WHERE labelable
)
