WITH appearances AS (
    SELECT r.id, r.kind, r.photo_id, r.x, r.y, r.w, r.h, r.cluster_id,
           r.embedding IS NOT NULL AS recognizable, r.model='manual' AS manual,
           r.model GLOB 'yolox22-person:*' AS body_only,
           p.excluded, p.captured_at,
           l.name AS label,
           CASE WHEN l.name IS NULL AND NOT p.excluded AND j.region_id IS NULL
                THEN r.suggested_name END AS suggestion
    FROM regions r JOIN photos p ON p.id=r.photo_id
    LEFT JOIN labels l ON l.region_id=r.id
    LEFT JOIN rejections j ON j.region_id=r.id AND j.name=r.suggested_name
    WHERE p.available
), members AS (
    SELECT *, kind || ':' || coalesce('name:' || lower(coalesce(label,suggestion)),
                                      cluster_id, 'single:' || id) AS subject
    FROM appearances
)
