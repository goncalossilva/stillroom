import unittest
from io import BytesIO

from PIL import Image

from worker.dates import PhotoDate, embedded_date, filename_date


class DateTest(unittest.TestCase):
    def jpeg_date(self, **params: object) -> PhotoDate:
        with BytesIO() as data:
            Image.new("RGB", (40, 20)).save(data, "JPEG", **params)
            with Image.open(data) as image:
                return embedded_date(image)

    def test_exif_keeps_local_time_and_pairs_each_offset_with_its_own_field(self) -> None:
        exif = Image.Exif()
        exif[306] = "2025:03:05 23:13:59"
        exif[0x8769] = {
            36867: "2024:02:29 00:01:02",
            36881: "+01:65",
            36868: "2024:03:01 22:23:24",
            36882: "-03:30",
            36880: "+05:30",
        }
        self.assertEqual(self.jpeg_date(exif=exif), ("2024-02-29T00:01:02", "camera"))
        exif[0x8769][36867] = "2023:02:29 00:01:02"
        self.assertEqual(self.jpeg_date(exif=exif), ("2024-03-01T22:23:24-03:30", "digitized"))
        exif[0x8769] = {36881: "-07:00", 36880: "+05:30"}
        self.assertEqual(self.jpeg_date(exif=exif), ("2025-03-05T23:13:59+05:30", "modified"))
        exif[0x8769] = {36881: "-07:00"}
        self.assertEqual(self.jpeg_date(exif=exif), ("2025-03-05T23:13:59", "modified"))
        exif[36867] = "1998:01:02"
        self.assertEqual(self.jpeg_date(exif=exif), ("1998-01-02", "camera"))

    def test_xmp_distinguishes_capture_from_resource_creation_and_rejects_entities(self) -> None:
        exif = Image.Exif()
        exif[36868] = "2025:02:03 22:33:44"
        packet = b"""<rdf:RDF xmlns:rdf="http://www.w3.org/1999/02/22-rdf-syntax-ns#">
          <rdf:Description xmlns:photo="http://ns.adobe.com/photoshop/1.0/"
              xmlns:c="http://ns.adobe.com/exif/1.0/" xmlns:xmp="http://ns.adobe.com/xap/1.0/"
              xmp:CreateDate="2020-03-04" xmp:DateTimeOriginal="2021-01-02" %s>
            %s
          </rdf:Description>
        </rdf:RDF>"""
        attr = b'photo:DateCreated="1997-04-03"'
        element = b"<c:DateTimeOriginal>2003-02-01T23:59:58-07:00</c:DateTimeOriginal>"
        self.assertEqual(
            self.jpeg_date(exif=exif, xmp=packet % (attr, element)),
            ("2003-02-01T23:59:58-07:00", "camera"),
        )
        self.assertEqual(self.jpeg_date(xmp=packet % (attr, b"")), ("1997-04-03", "camera"))
        with_entity = b'<!DOCTYPE rdf:RDF [<!ENTITY day "1997-04-03">]>' + packet % (
            b'photo:DateCreated="&day;"',
            b"",
        )
        for bad in (packet % (b"", b""), packet[:100], with_entity):
            self.assertEqual(
                self.jpeg_date(exif=exif, xmp=bad), ("2025-02-03T22:33:44", "digitized")
            )

    def test_iptc_creation_date_with_optional_local_time(self) -> None:
        def marker(fields: bytes) -> bytes:
            header = b"Photoshop 3.0\0" + b"8BIM\x04\x04\0\0" + len(fields).to_bytes(4)
            return b"\xff\xed" + (len(header + fields) + 2).to_bytes(2) + header + fields

        day = b"\x1c\x02\x37\x00\x08" + b"19970912"
        clock = b"\x1c\x02\x3c\x00\x0b" + b"004515+1030"
        self.assertEqual(
            self.jpeg_date(extra=marker(day + clock)), ("1997-09-12T00:45:15+10:30", "camera")
        )
        self.assertEqual(self.jpeg_date(extra=marker(day)), ("1997-09-12", "camera"))
        self.assertEqual(self.jpeg_date(extra=marker(b"broken")), (None, None))

    def test_only_complete_camera_names_supply_a_timestamp(self) -> None:
        for name in (
            "IMG_20240229_031415.JPG",
            "20240229_031415.heic",
            "IMG20240229031415.jpg",
            "IMG_20240229_031415_007.jpeg",
        ):
            self.assertEqual(filename_date(name), ("2024-02-29T03:14:15", "filename"), name)
        for name in (
            "PXL_20240229_031415.jpg",
            "PXL_20240229_031415002.jpg",
            "PXL_20240229_031415002.NIGHT_PORTRAIT.jpg",
            "PXL_20240229_031415002.MP.jpg",
            "PXL_20240229_031415002.PORTRAIT.jpg",
            "PXL_20240229_031415002.NIGHT.jpg",
            "IMG-20240229-WA0132.jpeg",
            "Screenshot_20240229_112233.png",
            "Screenshot 2024-02-29 at 11.22.33.png",
            "2024-02-29.jpg",
            "IMG_20240229.jpg",
        ):
            self.assertEqual(filename_date(name), ("2024-02-29", "filename_day"), name)
        for name in (
            "IMG_1234.jpg",
            "IMG_20240229_245959.jpg",
            "IMG-20230229-WA1234.jpg",
            "IMG_20240229_1234567.jpg",
            "IMG_20240229_123456_1234.jpg",
            "IMG202402290314159.jpg",
            "20240229031415.jpg",
            "PXL_20240229_251415002.MP.jpg",
            "PXL_20240229_03141500.NIGHT.jpg",
            "PXL_20240229_031415002.a293b81.jpg",
            "1020240229123456.jpg",
            "invoice_20240229_123456.jpg",
            "3c2b-20240229-5fae.jpg",
            "Screenshot_202402291.jpg",
        ):
            self.assertEqual(filename_date(name), (None, None), name)
