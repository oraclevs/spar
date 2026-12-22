use std::sync::OnceLock;
use std::time::{Instant as ClockInstant, SystemTime};

use jiff::civil::{Date, DateTime, Time};
use jiff::tz::{self, AmbiguousOffset, TimeZone};
use jiff::{SignedDuration, Span, Timestamp};

use crate::ast::SparType;
use crate::runtime::value::{ErrBox, OkBox};
use crate::runtime::{NativeFunction, NativeIntrinsic, NativeRegistry, Value};

use super::support::{error, object};

const NANOS_PER_MILLI: i64 = 1_000_000;
static CLOCK_ORIGIN: OnceLock<ClockInstant> = OnceLock::new();

#[derive(Debug)]
struct TimeFault {
    kind: &'static str,
    message: String,
    input: String,
}

impl TimeFault {
    fn new(kind: &'static str, message: impl Into<String>, input: impl Into<String>) -> Self {
        Self {
            kind,
            message: message.into(),
            input: input.into(),
        }
    }
}

type TimeResult = Result<Value, TimeFault>;

fn named(name: &str) -> SparType {
    SparType::Named(name.into())
}
fn result_type(ok: SparType) -> SparType {
    SparType::Applied {
        name: "Result".into(),
        arguments: vec![ok, named("TimeError")],
    }
}
fn finish(result: TimeResult) -> Value {
    match result {
        Ok(value) => Value::Result(Ok(OkBox::new(value))),
        Err(fault) => Value::Result(Err(ErrBox::new(object([
            ("kind", Value::String(fault.kind.into())),
            ("message", Value::String(fault.message)),
            ("input", Value::String(fault.input)),
        ])))),
    }
}
pub(crate) fn sleep_error(kind: &'static str, message: &str, input: &str) -> Value {
    finish(Err(TimeFault::new(kind, message, input)))
}
fn register_result(
    registry: &mut NativeRegistry,
    name: &'static str,
    params: Vec<(&str, SparType)>,
    ret: SparType,
    callback: impl Fn(&[Value]) -> TimeResult + Send + Sync + 'static,
) {
    registry
        .register(NativeFunction::sync(
            "nativeTime",
            name,
            params,
            result_type(ret),
            true,
            move |_context, args| Ok(finish(callback(args))),
        ))
        .unwrap_or_else(|_| panic!("nativeTime::{name} registration must be unique"));
}
fn integer(args: &[Value], index: usize, name: &str) -> Result<i64, TimeFault> {
    match args.get(index) {
        Some(Value::Int(value)) => Ok(*value),
        _ => Err(TimeFault::new(
            "invalid",
            format!("{name} must be an int"),
            name,
        )),
    }
}
fn text<'a>(args: &'a [Value], index: usize, name: &str) -> Result<&'a str, TimeFault> {
    match args.get(index) {
        Some(Value::String(value)) => Ok(value),
        _ => Err(TimeFault::new(
            "invalid",
            format!("{name} must be a string"),
            name,
        )),
    }
}
fn narrow<T: TryFrom<i64>>(value: i64, name: &str) -> Result<T, TimeFault> {
    T::try_from(value).map_err(|_| {
        TimeFault::new(
            "overflow",
            format!("{name} is out of range"),
            value.to_string(),
        )
    })
}
fn jiff_error(
    kind: &'static str,
    input: impl Into<String>,
    cause: impl std::fmt::Display,
) -> TimeFault {
    TimeFault::new(kind, cause.to_string(), input)
}
fn duration(nanos: i64) -> Value {
    object([("nanos", Value::Int(nanos))])
}
fn date(value: Date) -> Value {
    object([("iso", Value::String(value.to_string()))])
}
fn time(value: Time) -> Value {
    object([("iso", Value::String(value.to_string()))])
}
fn timestamp(value: Timestamp) -> Value {
    let nanos = value.as_nanosecond();
    object([
        (
            "seconds",
            Value::Int(nanos.div_euclid(1_000_000_000) as i64),
        ),
        (
            "nanosecond",
            Value::Int(nanos.rem_euclid(1_000_000_000) as i64),
        ),
    ])
}
fn zone(name: &str) -> Value {
    object([("id", Value::String(name.into()))])
}
fn zoned(value: Timestamp, name: &str) -> Value {
    object([("timestamp", timestamp(value)), ("zone", zone(name))])
}
fn local(value: DateTime) -> Value {
    object([("date", date(value.date())), ("time", time(value.time()))])
}
fn parse_date(input: &str) -> Result<Date, TimeFault> {
    input.parse().map_err(|e| jiff_error("parse", input, e))
}
fn parse_time(input: &str) -> Result<Time, TimeFault> {
    let bytes = input.as_bytes();
    let valid = bytes.len() >= 8
        && bytes[2] == b':'
        && bytes[5] == b':'
        && [0, 1, 3, 4, 6, 7]
            .iter()
            .all(|&index| bytes[index].is_ascii_digit())
        && (bytes.len() == 8
            || (bytes.len() <= 18
                && bytes.len() >= 10
                && bytes[8] == b'.'
                && bytes[9..].iter().all(u8::is_ascii_digit)));
    if !valid {
        return Err(TimeFault::new(
            "parse",
            "expected HH:MM:SS with up to nine fractional digits",
            input,
        ));
    }
    input.parse().map_err(|e| jiff_error("parse", input, e))
}
fn parse_rfc3339(input: &str) -> Result<Timestamp, TimeFault> {
    let (date, clock) = input
        .split_once('T')
        .ok_or_else(|| TimeFault::new("parse", "expected an RFC 3339 date and time", input))?;
    parse_date(date)?;
    let time = if let Some(time) = clock.strip_suffix('Z') {
        time
    } else {
        let offset_start = clock
            .rfind(['+', '-'])
            .ok_or_else(|| TimeFault::new("parse", "timestamp requires a UTC offset", input))?;
        let offset = &clock[offset_start..];
        let bytes = offset.as_bytes();
        if bytes.len() != 6
            || !matches!(bytes[0], b'+' | b'-')
            || bytes[3] != b':'
            || ![bytes[1], bytes[2], bytes[4], bytes[5]]
                .iter()
                .all(u8::is_ascii_digit)
            || offset[1..3].parse::<u8>().unwrap() > 23
            || offset[4..6].parse::<u8>().unwrap() > 59
        {
            return Err(TimeFault::new(
                "parse",
                "invalid RFC 3339 UTC offset",
                input,
            ));
        }
        &clock[..offset_start]
    };
    parse_time(time)?;
    input.parse().map_err(|e| jiff_error("parse", input, e))
}
fn parse_timestamp(
    args: &[Value],
    second_index: usize,
    nano_index: usize,
) -> Result<Timestamp, TimeFault> {
    let seconds = integer(args, second_index, "seconds")?;
    let nanos = integer(args, nano_index, "nanosecond")?;
    if !(0..1_000_000_000).contains(&nanos) {
        return Err(TimeFault::new(
            "invalidTime",
            "nanosecond must be 0 through 999999999",
            nanos.to_string(),
        ));
    }
    Timestamp::new(seconds, nanos as i32)
        .map_err(|e| jiff_error("overflow", seconds.to_string(), e))
}
fn load_zone_from(database: &tz::TimeZoneDatabase, name: &str) -> Result<TimeZone, TimeFault> {
    database.get(name).map_err(|e| {
        let kind = if database.get("UTC").is_ok() {
            "unknownTimeZone"
        } else {
            "missingTimeZoneData"
        };
        jiff_error(kind, name, e)
    })
}
fn load_zone(name: &str) -> Result<TimeZone, TimeFault> {
    load_zone_from(tz::db(), name)
}
fn resolve(value: DateTime, zone: &TimeZone, choice: &str) -> Result<Timestamp, TimeFault> {
    let ambiguous = zone.to_ambiguous_timestamp(value);
    if choice == "reject" {
        match ambiguous.offset() {
            AmbiguousOffset::Gap { .. } => {
                return Err(TimeFault::new(
                    "nonexistentLocalTime",
                    "local time falls in a timezone gap",
                    value.to_string(),
                ))
            }
            AmbiguousOffset::Fold { .. } => {
                return Err(TimeFault::new(
                    "ambiguousLocalTime",
                    "local time occurs twice in this timezone",
                    value.to_string(),
                ))
            }
            _ => {}
        }
    }
    match choice {
        "reject" => ambiguous.unambiguous(),
        "earlier" => ambiguous.earlier(),
        "later" => ambiguous.later(),
        _ => {
            return Err(TimeFault::new(
                "invalid",
                "disambiguation must be reject, earlier, or later",
                choice,
            ))
        }
    }
    .map_err(|e| jiff_error("overflow", value.to_string(), e))
}

fn local_parts(
    args: &[Value],
    date_index: usize,
    time_index: usize,
) -> Result<DateTime, TimeFault> {
    let date = parse_date(text(args, date_index, "date")?)?;
    let time = parse_time(text(args, time_index, "time")?)?;
    Ok(date.to_datetime(time))
}
fn checked_timestamp_add(value: Timestamp, nanos: i64) -> Result<Timestamp, TimeFault> {
    value
        .checked_add(SignedDuration::from_nanos(nanos))
        .map_err(|e| jiff_error("overflow", nanos.to_string(), e))
}

pub(crate) fn register(registry: &mut NativeRegistry) {
    use SparType::{Bool, Int, Str};
    let duration_type = named("Duration");
    let timestamp_type = named("Timestamp");
    let date_type = named("Date");
    let time_type = named("TimeOfDay");
    let local_type = named("LocalDateTime");
    let zone_type = named("TimeZone");
    let zoned_type = named("ZonedDateTime");

    registry
        .register(NativeFunction::sync_intrinsic(
            "nativeTime",
            "sleep",
            vec![("nanos", Int)],
            SparType::Applied {
                name: "Promise".into(),
                arguments: vec![result_type(Bool)],
            },
            true,
            NativeIntrinsic::TimeSleep,
        ))
        .expect("nativeTime::sleep registration must be unique");
    registry
        .register(NativeFunction::sync_intrinsic(
            "nativeTime",
            "cancelSleep",
            vec![(
                "wait",
                SparType::Applied {
                    name: "Promise".into(),
                    arguments: vec![result_type(Bool)],
                },
            )],
            Bool,
            true,
            NativeIntrinsic::TimeCancelSleep,
        ))
        .expect("nativeTime::cancelSleep registration must be unique");

    register_result(
        registry,
        "durationScaled",
        vec![("value", Int), ("factor", Int)],
        duration_type.clone(),
        |args| {
            let value = integer(args, 0, "value")?;
            let factor = integer(args, 1, "factor")?;
            value.checked_mul(factor).map(duration).ok_or_else(|| {
                TimeFault::new(
                    "overflow",
                    "duration exceeds signed 64-bit nanoseconds",
                    value.to_string(),
                )
            })
        },
    );
    registry
        .register(NativeFunction::sync(
            "nativeTime",
            "durationMillis",
            vec![("nanos", Int)],
            Int,
            true,
            |_ctx, args| {
                Ok(Value::Int(
                    super::support::int_arg(args, 0, "nanos")? / NANOS_PER_MILLI,
                ))
            },
        ))
        .expect("nativeTime::durationMillis registration must be unique");
    for (name, operation) in [
        (
            "durationAdd",
            i64::checked_add as fn(i64, i64) -> Option<i64>,
        ),
        ("durationSubtract", i64::checked_sub),
    ] {
        register_result(
            registry,
            name,
            vec![("left", Int), ("right", Int)],
            duration_type.clone(),
            move |args| {
                let left = integer(args, 0, "left")?;
                let right = integer(args, 1, "right")?;
                operation(left, right).map(duration).ok_or_else(|| {
                    TimeFault::new(
                        "overflow",
                        "duration arithmetic overflow",
                        format!("{left}, {right}"),
                    )
                })
            },
        );
    }
    register_result(
        registry,
        "durationMultiply",
        vec![("nanos", Int), ("factor", Int)],
        duration_type.clone(),
        |args| {
            let nanos = integer(args, 0, "nanos")?;
            let factor = integer(args, 1, "factor")?;
            nanos.checked_mul(factor).map(duration).ok_or_else(|| {
                TimeFault::new(
                    "overflow",
                    "duration arithmetic overflow",
                    format!("{nanos}, {factor}"),
                )
            })
        },
    );
    registry
        .register(NativeFunction::sync(
            "nativeTime",
            "instantNow",
            vec![],
            Int,
            true,
            |_ctx, _args| {
                let ticks = CLOCK_ORIGIN
                    .get_or_init(ClockInstant::now)
                    .elapsed()
                    .as_nanos();
                Ok(Value::Int(i64::try_from(ticks).map_err(|_| {
                    error("monotonic clock exceeds Instant range")
                })?))
            },
        ))
        .expect("nativeTime::instantNow registration must be unique");
    register_result(
        registry,
        "instantElapsed",
        vec![("ticks", Int)],
        duration_type.clone(),
        |args| {
            let start = integer(args, 0, "ticks")?;
            let now = i64::try_from(
                CLOCK_ORIGIN
                    .get_or_init(ClockInstant::now)
                    .elapsed()
                    .as_nanos(),
            )
            .map_err(|_| {
                TimeFault::new(
                    "overflow",
                    "monotonic clock exceeds Instant range",
                    start.to_string(),
                )
            })?;
            if start < 0 || start > now {
                return Err(TimeFault::new(
                    "clockFailure",
                    "Instant is outside this process clock",
                    start.to_string(),
                ));
            }
            Ok(duration(now - start))
        },
    );
    register_result(
        registry,
        "instantSince",
        vec![("later", Int), ("earlier", Int)],
        duration_type.clone(),
        |args| {
            let later = integer(args, 0, "later")?;
            let earlier = integer(args, 1, "earlier")?;
            let now = i64::try_from(
                CLOCK_ORIGIN
                    .get_or_init(ClockInstant::now)
                    .elapsed()
                    .as_nanos(),
            )
            .map_err(|_| TimeFault::new("overflow", "monotonic clock exceeds Instant range", ""))?;
            if earlier < 0 || later < earlier || later > now {
                return Err(TimeFault::new(
                    "clockFailure",
                    "Instant readings are invalid or out of order",
                    format!("{earlier}, {later}"),
                ));
            }
            Ok(duration(later - earlier))
        },
    );
    register_result(
        registry,
        "timestampNow",
        vec![],
        timestamp_type.clone(),
        |_args| {
            let value = Timestamp::try_from(SystemTime::now())
                .map_err(|e| jiff_error("clockFailure", "system clock", e))?;
            Ok(timestamp(value))
        },
    );
    register_result(
        registry,
        "timestampFromSeconds",
        vec![("value", Int)],
        timestamp_type.clone(),
        |args| {
            let value = integer(args, 0, "value")?;
            Timestamp::from_second(value)
                .map(timestamp)
                .map_err(|e| jiff_error("overflow", value.to_string(), e))
        },
    );
    register_result(
        registry,
        "timestampFromMilliseconds",
        vec![("value", Int)],
        timestamp_type.clone(),
        |args| {
            let value = integer(args, 0, "value")?;
            Timestamp::from_millisecond(value)
                .map(timestamp)
                .map_err(|e| jiff_error("overflow", value.to_string(), e))
        },
    );
    register_result(
        registry,
        "timestampFromNanoseconds",
        vec![("value", Int)],
        timestamp_type.clone(),
        |args| {
            let value = integer(args, 0, "value")?;
            Timestamp::from_nanosecond(i128::from(value))
                .map(timestamp)
                .map_err(|e| jiff_error("overflow", value.to_string(), e))
        },
    );
    register_result(
        registry,
        "timestampParse",
        vec![("text", Str)],
        timestamp_type.clone(),
        |args| {
            let input = text(args, 0, "text")?;
            parse_rfc3339(input).map(timestamp)
        },
    );
    register_result(
        registry,
        "timestampUnixMilliseconds",
        vec![("seconds", Int), ("nanosecond", Int)],
        Int,
        |args| {
            let value = parse_timestamp(args, 0, 1)?;
            Ok(Value::Int(value.as_millisecond()))
        },
    );
    register_result(
        registry,
        "timestampUnixNanoseconds",
        vec![("seconds", Int), ("nanosecond", Int)],
        Int,
        |args| {
            let value = parse_timestamp(args, 0, 1)?;
            Ok(Value::Int(i64::try_from(value.as_nanosecond()).map_err(
                |_| {
                    TimeFault::new(
                        "overflow",
                        "timestamp nanoseconds exceed signed 64-bit range",
                        value.to_string(),
                    )
                },
            )?))
        },
    );
    register_result(
        registry,
        "timestampAdd",
        vec![("seconds", Int), ("nanosecond", Int), ("nanos", Int)],
        timestamp_type.clone(),
        |args| {
            let value = parse_timestamp(args, 0, 1)?;
            Ok(timestamp(checked_timestamp_add(
                value,
                integer(args, 2, "nanos")?,
            )?))
        },
    );
    register_result(
        registry,
        "timestampSince",
        vec![
            ("seconds", Int),
            ("nanosecond", Int),
            ("earlierSeconds", Int),
            ("earlierNanosecond", Int),
        ],
        duration_type.clone(),
        |args| {
            let later = parse_timestamp(args, 0, 1)?;
            let earlier = parse_timestamp(args, 2, 3)?;
            let nanos = later.as_nanosecond() - earlier.as_nanosecond();
            Ok(duration(i64::try_from(nanos).map_err(|_| {
                TimeFault::new(
                    "overflow",
                    "duration exceeds signed 64-bit nanoseconds",
                    nanos.to_string(),
                )
            })?))
        },
    );
    register_result(
        registry,
        "timestampFormat",
        vec![("seconds", Int), ("nanosecond", Int)],
        Str,
        |args| Ok(Value::String(parse_timestamp(args, 0, 1)?.to_string())),
    );

    register_result(
        registry,
        "dateNew",
        vec![("year", Int), ("month", Int), ("day", Int)],
        date_type.clone(),
        |args| {
            let year = integer(args, 0, "year")?;
            let month = integer(args, 1, "month")?;
            let day = integer(args, 2, "day")?;
            Date::new(
                narrow(year, "year")?,
                narrow(month, "month")?,
                narrow(day, "day")?,
            )
            .map(date)
            .map_err(|e| jiff_error("invalidDate", format!("{year}-{month}-{day}"), e))
        },
    );
    register_result(
        registry,
        "dateParse",
        vec![("text", Str)],
        date_type.clone(),
        |args| Ok(date(parse_date(text(args, 0, "text")?)?)),
    );
    register_result(
        registry,
        "dateToday",
        vec![("zone", Str)],
        date_type.clone(),
        |args| {
            let zone = load_zone(text(args, 0, "zone")?)?;
            let now = Timestamp::try_from(SystemTime::now())
                .map_err(|e| jiff_error("clockFailure", "system clock", e))?;
            Ok(date(zone.to_datetime(now).date()))
        },
    );
    register_result(
        registry,
        "dateAddDays",
        vec![("iso", Str), ("days", Int)],
        date_type.clone(),
        |args| {
            let input = text(args, 0, "iso")?;
            let days = integer(args, 1, "days")?;
            parse_date(input)?
                .checked_add(Span::new().days(days))
                .map(date)
                .map_err(|e| jiff_error("overflow", input, e))
        },
    );
    register_result(
        registry,
        "dateAddMonths",
        vec![("iso", Str), ("months", Int)],
        date_type.clone(),
        |args| {
            let input = text(args, 0, "iso")?;
            let months = integer(args, 1, "months")?;
            parse_date(input)?
                .checked_add(Span::new().months(months))
                .map(date)
                .map_err(|e| jiff_error("overflow", input, e))
        },
    );
    register_result(
        registry,
        "timeNew",
        vec![
            ("hour", Int),
            ("minute", Int),
            ("second", Int),
            ("nanosecond", Int),
        ],
        time_type.clone(),
        |args| {
            let hour = integer(args, 0, "hour")?;
            let minute = integer(args, 1, "minute")?;
            let second = integer(args, 2, "second")?;
            let nanos = integer(args, 3, "nanosecond")?;
            Time::new(
                narrow(hour, "hour")?,
                narrow(minute, "minute")?,
                narrow(second, "second")?,
                narrow(nanos, "nanosecond")?,
            )
            .map(time)
            .map_err(|e| {
                jiff_error(
                    "invalidTime",
                    format!("{hour}:{minute}:{second}.{nanos}"),
                    e,
                )
            })
        },
    );
    register_result(
        registry,
        "timeParse",
        vec![("text", Str)],
        time_type.clone(),
        |args| Ok(time(parse_time(text(args, 0, "text")?)?)),
    );
    register_result(
        registry,
        "localParse",
        vec![("text", Str)],
        local_type.clone(),
        |args| {
            let input = text(args, 0, "text")?;
            let (date, time) = input.split_once('T').ok_or_else(|| {
                TimeFault::new("parse", "expected ISO local date and time", input)
            })?;
            parse_date(date)?;
            parse_time(time)?;
            let value: DateTime = input.parse().map_err(|e| jiff_error("parse", input, e))?;
            Ok(local(value))
        },
    );
    register_result(
        registry,
        "localResolve",
        vec![("date", Str), ("time", Str), ("zone", Str), ("choice", Str)],
        zoned_type.clone(),
        |args| {
            let value = local_parts(args, 0, 1)?;
            let name = text(args, 2, "zone")?;
            let zone = load_zone(name)?;
            Ok(zoned(
                resolve(value, &zone, text(args, 3, "choice")?)?,
                name,
            ))
        },
    );
    register_result(
        registry,
        "zoneLoad",
        vec![("name", Str)],
        zone_type,
        |args| {
            let name = text(args, 0, "name")?;
            let zone_value = load_zone(name)?;
            Ok(zone(zone_value.iana_name().unwrap_or(name)))
        },
    );
    register_result(
        registry,
        "zonedLocal",
        vec![("seconds", Int), ("nanosecond", Int), ("zone", Str)],
        local_type,
        |args| {
            let value = parse_timestamp(args, 0, 1)?;
            let zone = load_zone(text(args, 2, "zone")?)?;
            Ok(local(zone.to_datetime(value)))
        },
    );
    register_result(
        registry,
        "zonedOffset",
        vec![("seconds", Int), ("nanosecond", Int), ("zone", Str)],
        Int,
        |args| {
            let value = parse_timestamp(args, 0, 1)?;
            let zone = load_zone(text(args, 2, "zone")?)?;
            Ok(Value::Int(i64::from(zone.to_offset(value).seconds())))
        },
    );
    register_result(
        registry,
        "zonedFormat",
        vec![("seconds", Int), ("nanosecond", Int), ("zone", Str)],
        Str,
        |args| {
            let value = parse_timestamp(args, 0, 1)?;
            let zone = load_zone(text(args, 2, "zone")?)?;
            Ok(Value::String(value.to_zoned_datetime(zone).to_string()))
        },
    );
    register_result(
        registry,
        "zonedAdd",
        vec![
            ("seconds", Int),
            ("nanosecond", Int),
            ("zone", Str),
            ("nanos", Int),
        ],
        zoned_type.clone(),
        |args| {
            let value = parse_timestamp(args, 0, 1)?;
            let name = text(args, 2, "zone")?;
            load_zone(name)?;
            Ok(zoned(
                checked_timestamp_add(value, integer(args, 3, "nanos")?)?,
                name,
            ))
        },
    );
    register_result(
        registry,
        "zonedAddCalendar",
        vec![
            ("seconds", Int),
            ("nanosecond", Int),
            ("zone", Str),
            ("months", Int),
            ("days", Int),
            ("choice", Str),
        ],
        zoned_type,
        |args| {
            let value = parse_timestamp(args, 0, 1)?;
            let name = text(args, 2, "zone")?;
            let zone = load_zone(name)?;
            let months = integer(args, 3, "months")?;
            let days = integer(args, 4, "days")?;
            let adjusted = zone
                .to_datetime(value)
                .checked_add(Span::new().months(months).days(days))
                .map_err(|e| jiff_error("overflow", format!("{months} months, {days} days"), e))?;
            Ok(zoned(
                resolve(adjusted, &zone, text(args, 5, "choice")?)?,
                name,
            ))
        },
    );
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::error::Span;
    use crate::runtime::RuntimeContext;

    fn call(name: &str, args: &[Value]) -> Value {
        let mut registry = NativeRegistry::new();
        register(&mut registry);
        let id = registry.get("nativeTime", name).unwrap().0;
        let mut context = RuntimeContext::new(std::path::PathBuf::from("/tmp"));
        registry
            .call(id, &mut context, args, &Span::dummy())
            .unwrap()
    }
    fn ok(value: Value) -> Value {
        match value {
            Value::Result(Ok(value)) => *value.value,
            other => panic!("expected Ok, got {other:?}"),
        }
    }
    fn error_kind(value: Value) -> String {
        let Value::Result(Err(error)) = value else {
            panic!("expected Err");
        };
        let Value::Object(fields) = *error.value else {
            panic!("expected TimeError object");
        };
        let Some(Value::String(kind)) = fields.get("kind") else {
            panic!("expected TimeError.kind");
        };
        kind.clone()
    }

    #[test]
    fn duration_and_timestamp_boundaries() {
        assert_eq!(
            error_kind(call(
                "durationScaled",
                &[Value::Int(i64::MAX), Value::Int(2)]
            )),
            "overflow"
        );
        assert_eq!(
            error_kind(call(
                "timestampUnixNanoseconds",
                &[Value::Int(253_402_300_799), Value::Int(0)]
            )),
            "overflow"
        );
        let Value::Object(fields) = ok(call("timestampFromMilliseconds", &[Value::Int(-1)])) else {
            panic!("expected Timestamp");
        };
        assert_eq!(fields.get("seconds"), Some(&Value::Int(-1)));
        assert_eq!(fields.get("nanosecond"), Some(&Value::Int(999_000_000)));
        assert_eq!(
            error_kind(call("timestampFormat", &[Value::Int(0), Value::Int(-1)])),
            "invalidTime"
        );
        for malformed in [
            "2024-01-01T00:00:00+25:00",
            "2024-01-01T00:00:00+01:60",
            "2024-01-01T00:00:00",
            "2024-01-01T00:00Z",
        ] {
            assert_eq!(
                error_kind(call("timestampParse", &[Value::String(malformed.into())])),
                "parse",
                "{malformed}"
            );
        }
        assert_eq!(
            error_kind(call("timeParse", &[Value::String("12:34".into())])),
            "parse"
        );
        assert_eq!(
            error_kind(call(
                "localParse",
                &[Value::String("2024-01-01T12:34".into())]
            )),
            "parse"
        );
    }

    #[test]
    fn timezone_database_failure_is_distinct_from_unknown_name() {
        assert_eq!(
            load_zone_from(&tz::TimeZoneDatabase::none(), "Africa/Lagos")
                .unwrap_err()
                .kind,
            "missingTimeZoneData"
        );
        assert_eq!(
            load_zone("Mars/Olympus").unwrap_err().kind,
            "unknownTimeZone"
        );
        for name in [
            "UTC",
            "Africa/Lagos",
            "America/New_York",
            "Europe/London",
            "Asia/Tokyo",
        ] {
            assert!(load_zone(name).is_ok(), "{name}");
        }
    }

    #[test]
    fn calendar_resolution_reports_gaps_and_folds() {
        let zone = load_zone("America/New_York").unwrap();
        let gap: DateTime = "2024-03-10T02:30:00".parse().unwrap();
        let fold: DateTime = "2024-11-03T01:30:00".parse().unwrap();
        assert_eq!(
            resolve(gap, &zone, "reject").unwrap_err().kind,
            "nonexistentLocalTime"
        );
        assert_eq!(
            resolve(fold, &zone, "reject").unwrap_err().kind,
            "ambiguousLocalTime"
        );
        let earlier = resolve(fold, &zone, "earlier").unwrap();
        let later = resolve(fold, &zone, "later").unwrap();
        assert_eq!(later.duration_since(earlier).as_nanos(), 3_600_000_000_000);
    }

    #[test]
    fn date_day_roundtrip_across_centuries() {
        for year in (1600..=2400).step_by(17) {
            for month in 1..=12 {
                for day in [1, 15, 28] {
                    let iso = Date::new(year, month, day).unwrap().to_string();
                    let Value::Object(next) = ok(call(
                        "dateAddDays",
                        &[Value::String(iso.clone()), Value::Int(1)],
                    )) else {
                        panic!("expected Date");
                    };
                    let Some(Value::String(next_iso)) = next.get("iso") else {
                        panic!("expected Date.iso");
                    };
                    let Value::Object(previous) = ok(call(
                        "dateAddDays",
                        &[Value::String(next_iso.clone()), Value::Int(-1)],
                    )) else {
                        panic!("expected Date");
                    };
                    assert_eq!(previous.get("iso"), Some(&Value::String(iso)));
                }
            }
        }
    }
}
