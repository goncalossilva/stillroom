//! Frames receive whole UTC seconds, regardless of the incoming instant's offset or precision.
use jiff::Timestamp;

pub(crate) fn stamp(time: Timestamp) -> String {
    format!("{time:.0}")
}

pub(crate) fn parse(text: &str) -> Result<Timestamp, String> {
    text.parse::<Timestamp>().map_err(|error| error.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn frame_format_requires_an_instant_and_emits_whole_utc_seconds() -> Result<(), String> {
        assert_eq!(
            stamp(parse("2027-01-02T00:01:02.999+01:00")?),
            "2027-01-01T23:01:02Z"
        );
        for invalid in [
            "2027-01-01T23:01:02",
            "2027-02-30T00:00:00Z",
            "not a timestamp",
        ] {
            assert!(parse(invalid).is_err(), "accepted {invalid}");
        }
        Ok(())
    }
}
