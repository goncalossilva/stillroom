"""Photo dates stay on the day at the camera, even when an offset is known."""

import re
import struct
from datetime import date, datetime
from typing import TYPE_CHECKING, NamedTuple
from xml.etree import ElementTree

if TYPE_CHECKING:
    from PIL.ImageFile import ImageFile


class PhotoDate(NamedTuple):
    value: str | None = None
    source: str | None = None


# A scan can be years newer than the photo. A filename day is still more
# useful than the date of the last edit or copy.
PRIORITY = ("camera", "filename", "digitized", "filename_day", "modified", "file", None)


def upload_date(
    saved: PhotoDate, embedded: PhotoDate, old_name: str | None, name: str | None, modified: str
) -> PhotoDate:
    # Legacy imports sometimes attached the original offset to the modification
    # time. Compare local seconds; don't displace an unidentified date with a guess.
    if (
        saved.value
        and not saved.source
        and embedded.source != "camera"
        and (embedded.value or "")[:19] != saved.value[:19]
    ):
        return saved
    file_day = _local(modified) if re.fullmatch(r"[0-9]{4}-[0-9]{2}-[0-9]{2}", modified) else None
    options = [saved, embedded, filename_date(old_name), filename_date(name)]
    if file_day:
        options.append(PhotoDate(file_day, "file"))
    # Keep the first evidence of equal quality on an exact reupload.
    return min(options, key=lambda item: PRIORITY.index(item.source))


def filename_date(name: str | None) -> PhotoDate:
    if not name:
        return PhotoDate()
    stem = re.sub(r"\.(?:jpe?g|hei[cf]|png)$", "", name.lower())
    # Match the entire camera name, never a run of digits inside an ID.
    compact_day = r"((?:19|20)[0-9]{6})"
    clock = r"([0-9]{6})"
    timestamp = f"{compact_day}_{clock}"
    camera = (
        re.fullmatch(rf"(?:dsc_)?{timestamp}", stem)
        or re.fullmatch(rf"img_{timestamp}(?:_[0-9]{{3}})?", stem)
        or re.fullmatch(rf"img{compact_day}{clock}", stem)
    )
    if camera and (stamp := _local(camera[1], camera[2])):
        return PhotoDate(stamp, "filename")

    # Pixel names often use UTC. Check the clock but don't present it as local time.
    mode = r"(?:\.[a-z]{2,12}(?:_[a-z]{2,12})?)?"
    pixel = re.fullmatch(rf"pxl_{timestamp}(?:[0-9]{{3}})?{mode}", stem)
    if pixel and (stamp := _local(pixel[1], pixel[2])):
        return PhotoDate(stamp[:10], "filename_day")

    # A clock on a screenshot or exported file need not describe capture.
    day = r"((?:19|20)[0-9]{2}(?:[0-9]{4}|-[0-9]{2}-[0-9]{2}))"
    estimate = (
        re.fullmatch(rf"(?:img[_-])?{day}", stem)
        or re.fullmatch(rf"img-{day}-wa[0-9]{{4}}", stem)
        or re.fullmatch(rf"(?:screen ?shot|whatsapp image|signal)[ _-]{day}(?:[ _-].+)?", stem)
    )
    if estimate and (stamp := _local(estimate[1])):
        return PhotoDate(stamp, "filename_day")
    return PhotoDate()


def embedded_date(image: ImageFile) -> PhotoDate:
    from PIL.ExifTags import IFD, Base

    exif = image.getexif()
    try:
        tags = exif.get_ifd(IFD.Exif)
    except IndexError, OSError, OverflowError, TypeError, ValueError, struct.error:
        tags = {}

    def read(field: Base, zone: Base) -> str | None:
        offset = tags.get(zone) or exif.get(zone)
        return _timestamp(tags.get(field), offset) or _timestamp(exif.get(field), offset)

    original = (
        read(Base.DateTimeOriginal, Base.OffsetTimeOriginal)
        or _xmp(image.info.get("xmp"))
        or _iptc(image)
    )
    if original:
        return PhotoDate(original, "camera")
    if digitized := read(Base.DateTimeDigitized, Base.OffsetTimeDigitized):
        return PhotoDate(digitized, "digitized")
    if modified := read(Base.DateTime, Base.OffsetTime):
        return PhotoDate(modified, "modified")
    return PhotoDate()


class _XmpTree(ElementTree.TreeBuilder):
    def doctype(self, name: str, pubid: str | None, system: str | None) -> None:
        # Reject the DTD before the parser reads any entity declarations.
        raise ValueError("Unexpected XMP doctype")


def _xmp(packet: object) -> str | None:
    if not isinstance(packet, bytes) or len(packet) > 256 * 1024:
        return None
    try:
        root = ElementTree.fromstring(
            packet.rstrip(b"\x00"), parser=ElementTree.XMLParser(target=_XmpTree())
        )
    except ElementTree.ParseError, LookupError, ValueError:
        return None
    # XMP CreateDate is the creation of the digital resource, not necessarily
    # the photo. Match only capture properties in their actual namespaces.
    for key in (
        "{http://ns.adobe.com/exif/1.0/}DateTimeOriginal",
        "{http://ns.adobe.com/photoshop/1.0/}DateCreated",
    ):
        for node in root.iter():
            if stamp := _timestamp(node.text if node.tag == key else node.get(key)):
                return stamp
    return None


def _iptc(image: ImageFile) -> str | None:
    from PIL.IptcImagePlugin import getiptcinfo

    try:
        fields = getiptcinfo(image) or {}
    except OSError, OverflowError, SyntaxError, TypeError, ValueError, struct.error:
        return None
    # IIM Date Created / Time Created, not Digital Creation Date / Time.
    day, clock = fields.get((2, 55)), fields.get((2, 60))
    if not isinstance(day, bytes) or not re.fullmatch(rb"[0-9]{8}", day):
        return None
    if isinstance(clock, bytes) and (match := re.fullmatch(rb"([0-9]{6})(.*)", clock)):
        stamp = _local(day.decode(), match[1].decode(), match[2].decode(errors="replace"))
        if stamp:
            return stamp
    return _local(day.decode())


def _timestamp(raw: object, offset: object = None) -> str | None:
    if not isinstance(raw, str):
        return None
    match = re.fullmatch(
        r"(\d{4}(?:-\d\d-\d\d|:\d\d:\d\d))"
        r"(?:[T ](\d\d:\d\d(?::\d\d(?:\.\d+)?)?)(Z|[+-]\S*)?)?",
        raw.strip(" \t\r\n\x00"),
        re.ASCII,
    )
    if not match:
        return None
    return _local(match[1].replace(":", "-"), match[2], match[3] or offset)


def _local(day: str, clock: str | None = None, offset: object = None) -> str | None:
    try:
        if not clock:
            return date.fromisoformat(day).isoformat()
        stamp = datetime.fromisoformat(f"{day}T{clock}").isoformat()
    except ValueError:
        return None
    # A broken offset must not discard an otherwise valid local time.
    if isinstance(offset, str):
        offset = offset.strip(" \t\r\n\x00")
        if offset == "Z":
            return stamp + "+00:00"
        zone = re.fullmatch(r"([+-])([0-9]{2}):?([0-5][0-9])", offset)
        if zone and (zone[2], zone[3]) <= ("14", "00"):
            return f"{stamp}{zone[1]}{zone[2]}:{zone[3]}"
    return stamp
