-- Compare final upright face boxes, not body boxes or hand-drawn annotations.
-- A group of similarly small faces still belongs in Subjects.
CREATE VIEW IF NOT EXISTS classified_regions AS
SELECT r.*, CASE
    WHEN r.kind <> 'person' THEN 0
    WHEN r.model GLOB 'yolox22-person:*' THEN r.w*r.h < 0.02
    WHEN r.model GLOB 'yunet*' AND r.w*r.h < 0.005 THEN EXISTS (
        SELECT 1 FROM regions f WHERE f.photo_id=r.photo_id AND f.id<>r.id
          AND f.kind='person' AND f.model GLOB 'yunet*' AND f.w*f.h >= 4*(r.w*r.h)
    )
    ELSE 0
END AS background
FROM regions r;
