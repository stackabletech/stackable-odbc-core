//! Conversion of numeric parameter data to the SQL type the application
//! declared at `SQLBindParameter`.
//!
//! This module is the [C to SQL: Numeric] table, transcribed, and the third
//! sibling of [`crate::param_convert`] (Character) and
//! [`crate::binary_convert`] (Binary). It exists for the reason they do:
//! [`crate::backend::Backend::execute`] receives only `&[ColumnValue]`, so the
//! declared `ParameterType` never reaches the backend. If core does not honour
//! it, nobody does, and a value bound `SQL_C_DOUBLE` + `SQL_VARCHAR(3)` reaches
//! the data source unchecked.
//!
//! # Not a model: what AWS's driver implements
//!
//! [`crate::binary_convert`] cites AWS's Redshift driver for byte order, a
//! question the spec does not answer. It is *not* a guide to coverage here: of
//! this table's six rows that driver implements the integer half of one, plus a
//! declared-precision check for `SQL_C_NUMERIC` to `DECIMAL`. Its `22015` sites
//! belong to the interval *source* table, not to this one. Core follows the
//! spec where the spec is clear, which for this table is everywhere.
//!
//! # `SQL_C_BIT` is not a source here
//!
//! It has its own *C to SQL: Bit* table. `SQL_BIT` appears below only as a
//! *target*, which is this table's fifth row.
//!
//! # Non-finite values are decided per target
//!
//! Row 4's test is "data is within the range of the data type to which the
//! number is being converted", and an IEEE-754 `f32`/`f64` represents NaN and
//! both infinities, so a float target accepts them. An integer, `SQL_BIT`,
//! `DECIMAL` or interval target cannot hold either, so those are `22003`. NaN
//! needs an explicit test wherever it is rejected: it compares false against
//! every bound, so `value < MIN || value > MAX` would let it through.
//!
//! A `SQL_C_FLOAT` or `SQL_C_DOUBLE` source is the only way a non-finite value
//! reaches this module: [`crate::param_convert::parse_numeric_literal`] rejects
//! `inf` and `NaN` outright, so a [`DecimalLiteral`] can never carry one.
//!
//! [C to SQL: Numeric]: https://learn.microsoft.com/en-us/sql/odbc/reference/appendixes/c-to-sql-numeric

use odbc_sys::{CDataType, Interval, SqlDataType};

use crate::{
    errors::OdbcError,
    param_convert::{DecimalLiteral, check_declared_char_size, parse_numeric_literal, truncation},
    types::{
        ColumnValue, NANOS_PER_DAY, NANOS_PER_HOUR, NANOS_PER_MINUTE, NANOS_PER_SECOND,
        SQL_INTERVAL_SECOND, SQL_INTERVAL_YEAR, SqlState, ULen, interval_from_raw,
        is_interval_sql_type,
    },
};

/// Whether an interval's precision is a single field.
///
/// Lives here rather than beside the constants because it is this table's
/// footnote rather than a general fact: an exact numeric "cannot be converted
/// to an interval SQL type whose interval precision is not a single field".
/// Its sibling [`is_interval_sql_type`] *is* a general fact and lives with the
/// constants, where the descriptor consistency check also reaches it.
fn is_single_field_interval(t: SqlDataType) -> bool {
    (SQL_INTERVAL_YEAR.0..=SQL_INTERVAL_SECOND.0).contains(&t.0)
}

/// A numeric parameter, canonicalised from the table's fourteen C types.
///
/// The split is the spec's own: its interval footnote is stated in terms of the
/// "exact numeric" C types as against the "approximate" ones, and only exact
/// values convert to an interval at all.
pub(crate) enum NumericParam {
    /// Every integer C type and `SQL_C_NUMERIC`.
    ///
    /// Carried as a [`DecimalLiteral`] rather than an `i128` so a
    /// `DECIMAL(38,10)` parameter reaches the backend without passing through
    /// `f64`'s 53 bits of mantissa.
    Exact(DecimalLiteral),
    /// `SQL_C_FLOAT` and `SQL_C_DOUBLE`.
    Approx {
        /// The value, widened to `f64` if it arrived as `f32`.
        value: f64,
        /// Whether the source was `SQL_C_FLOAT` rather than `SQL_C_DOUBLE`.
        ///
        /// Rows 1 and 2 are what need this, not row 4. Rendering differs by
        /// source width: `1.15f32` widened to `f64` prints as
        /// `1.1499999761581421`, so a `SQL_C_FLOAT` bound to a `VARCHAR(6)`
        /// would be rejected for digits the application never supplied. The
        /// renderer must format at the source's own precision.
        single: bool,
    },
}

/// A converted parameter, and the optional warning the conversion raised.
///
/// The warning is the table's footnote [b]: "a driver may optionally return
/// SQL_SUCCESS_WITH_INFO and 01S07 when there is a fractional truncation". The
/// value is still sent, which is what makes it a warning rather than an error,
/// and why it cannot simply be an `Err`.
pub(crate) struct Converted {
    /// The value to hand the backend.
    pub value: ColumnValue,
    /// A diagnostic to post alongside it, without failing the call.
    pub warning: Option<OdbcError>,
}

impl Converted {
    /// A conversion that raised nothing.
    fn clean(value: ColumnValue) -> Self {
        Self {
            value,
            warning: None,
        }
    }
}

impl NumericParam {
    /// An exact integer source: every one of the table's integer C types.
    pub(crate) fn exact_integer(value: i128) -> Self {
        NumericParam::Exact(DecimalLiteral::from_integer(value))
    }

    /// A `SQL_C_NUMERIC` source, from the decimal string its struct renders to.
    ///
    /// `None` only if that string is not a *numeric-literal*, which core's own
    /// renderer cannot produce; the caller turns it into a diagnostic rather
    /// than panicking, because this runs inside an FFI call.
    pub(crate) fn exact_text(text: &str) -> Option<Self> {
        parse_numeric_literal(text).map(NumericParam::Exact)
    }

    /// An approximate source: `SQL_C_FLOAT` or `SQL_C_DOUBLE`.
    pub(crate) fn approx(value: f64, single: bool) -> Self {
        NumericParam::Approx { value, single }
    }

    /// The value as an `f64`, for the rows whose test is a magnitude.
    ///
    /// An exact literal too large for `f64` parses to an infinity, which the
    /// two callers either accept (row 4, where the target represents it) or
    /// reject (row 5) on their own terms. `unwrap_or` rather than `unwrap`:
    /// it states the value the failing branch takes instead of panicking
    /// inside an FFI call.
    fn as_f64(&self) -> f64 {
        match self {
            NumericParam::Exact(literal) => {
                literal.to_decimal_string().parse().unwrap_or(f64::INFINITY)
            }
            NumericParam::Approx { value, .. } => *value,
        }
    }

    /// Render at the source's own precision.
    ///
    /// Rows 1 and 2 measure "number of digits ... including the minus sign,
    /// decimal point, and exponent", which is the length of this string.
    fn render(&self) -> String {
        match self {
            NumericParam::Exact(literal) => literal.to_decimal_string(),
            NumericParam::Approx {
                value,
                single: true,
            } => (*value as f32).to_string(),
            NumericParam::Approx {
                value,
                single: false,
            } => value.to_string(),
        }
    }
}

/// A target this table does not convert the given numeric C type to.
///
/// `pub(crate)` so `SQLBindParameter`'s refusal and this module's own carry the
/// same message; an application should not be able to tell the two apart.
pub(crate) fn unsupported_target(sql_type: SqlDataType) -> OdbcError {
    OdbcError::general(
        format!("A numeric parameter cannot be converted to {sql_type:?}"),
        SqlState::restricted_data_type_attribute_violation(),
    )
}

/// Convert a numeric parameter to the declared SQL type.
///
/// `col_size` is `SQLBindParameter`'s `ColumnSize`, `decimal_digits` its
/// `DecimalDigits`, and `interval_precision` the IPD's
/// `SQL_DESC_DATETIME_INTERVAL_PRECISION`.
///
/// Spec: <https://learn.microsoft.com/en-us/sql/odbc/reference/appendixes/c-to-sql-numeric>
pub(crate) fn numeric_to_sql_type(
    value: NumericParam,
    sql_type: SqlDataType,
    col_size: ULen,
    decimal_digits: i16,
    interval_precision: i32,
) -> Result<Converted, OdbcError> {
    tracing::trace!(
        "numeric_to_sql_type: declared as {:?}, column size {}, scale {}",
        sql_type,
        col_size,
        decimal_digits
    );

    // Rows 1 and 2. Both measure the rendered number; the narrow row counts
    // characters and the wide row UTF-16 code units, which is the only
    // difference between them.
    //
    // Core renders rather than passing the numeric value through, so the length
    // it checks is the value that is sent. Counting a canonical rendering and
    // then handing the backend the original number would let a backend that
    // renders `3.14` as `3.140000` put eight characters on the wire after a
    // check that passed four.
    if sql_type == SqlDataType::CHAR
        || sql_type == SqlDataType::VARCHAR
        || sql_type == SqlDataType::EXT_LONG_VARCHAR
    {
        let text = value.render();
        check_declared_char_size(text.chars().count(), col_size)?;
        return Ok(Converted::clean(ColumnValue::String(text)));
    }
    if sql_type == SqlDataType::EXT_W_CHAR
        || sql_type == SqlDataType::EXT_W_VARCHAR
        || sql_type == SqlDataType::EXT_W_LONG_VARCHAR
    {
        let text = value.render();
        check_declared_char_size(text.encode_utf16().count(), col_size)?;
        return Ok(Converted::clean(ColumnValue::String(text)));
    }

    // Row 3, the decimal half. `DECIMAL` and `NUMERIC` share this row with the
    // four integer types, but not its test: this half counts digits against the
    // declared precision and scale, where the integer half compares against the
    // target's own range.
    if sql_type == SqlDataType::DECIMAL || sql_type == SqlDataType::NUMERIC {
        let literal = value.as_exact(sql_type)?;
        let text = literal.to_decimal_string();

        // A `ColumnSize` of 0 states that the application declared no size,
        // exactly as it does for the character rows above; a negative scale is
        // a rounding instruction core has none to apply, so both disable the
        // check rather than being read literally.
        let declared = (col_size > 0)
            .then(|| usize::try_from(decimal_digits).ok())
            .flatten();
        let Some(scale) = declared else {
            return Ok(Converted::clean(ColumnValue::Decimal(text)));
        };

        if literal.whole_digits() > col_size.saturating_sub(scale) {
            return Err(out_of_range(&text, sql_type));
        }

        // Fractional truncation is this row's "n/a" case, not an error, which
        // is the difference from the character table, which refuses it. The
        // value is converted to the declared scale so that what is sent matches
        // what the warning describes, rather than leaving the data source to
        // apply a rounding policy core just claimed was a truncation.
        if literal.required_scale() > scale {
            let truncated = literal.truncated_to_scale(scale);
            return Ok(Converted {
                value: ColumnValue::Decimal(truncated.to_decimal_string()),
                warning: Some(fractional_truncation(&text, sql_type)),
            });
        }
        return Ok(Converted::clean(ColumnValue::Decimal(text)));
    }

    // Row 3, the integer half.
    if let Some(target) = IntegerTarget::of(sql_type) {
        let literal = value.as_exact(sql_type)?;
        let text = literal.to_decimal_string();
        let truncated = !literal.fraction_is_zero();
        let converted = literal
            .to_integer()
            .and_then(|v| target.narrow(v))
            .ok_or_else(|| out_of_range(&text, sql_type))?;
        return Ok(Converted {
            value: converted,
            // Raised only once the value is known to fit. A value that cannot
            // be sent at all is the error above, and reporting both would tell
            // the application its parameter was truncated when it was refused.
            warning: truncated.then(|| fractional_truncation(&text, sql_type)),
        });
    }

    // Row 4. This is the one row that accepts a non-finite value: its test is
    // "data is within the range of the data type to which the number is being
    // converted", and an IEEE-754 float represents NaN and both infinities.
    // Only a value that is finite *and* outside the target's range fails, so
    // the `is_finite` guard is what keeps NaN from being read as out of range,
    // NaN comparing false against every bound.
    if sql_type == SqlDataType::REAL {
        let v = value.as_f64();
        if v.is_finite() && (v > f64::from(f32::MAX) || v < f64::from(f32::MIN)) {
            return Err(out_of_range(&value.render(), sql_type));
        }
        return Ok(Converted::clean(ColumnValue::F32(v as f32)));
    }
    if sql_type == SqlDataType::FLOAT || sql_type == SqlDataType::DOUBLE {
        // Every `f64` is within `f64`'s range, so the only way to leave it is
        // an exact literal too large to parse back, which `as_f64` reports as
        // an infinity, and an infinity is representable here.
        return Ok(Converted::clean(ColumnValue::F64(value.as_f64())));
    }

    // Row 5. Three outcomes, and the middle one is 22001 where its neighbours
    // are 22003: a value strictly between 0 and 2 is one the target truncates
    // to a bit, where anything outside that band is one it cannot hold at all.
    if sql_type == SqlDataType::EXT_BIT {
        let v = value.as_f64();
        if !v.is_finite() || !(0.0..2.0).contains(&v) {
            return Err(out_of_range(&value.render(), sql_type));
        }
        if v == 0.0 {
            return Ok(Converted::clean(ColumnValue::Bool(false)));
        }
        if v == 1.0 {
            return Ok(Converted::clean(ColumnValue::Bool(true)));
        }
        return Err(truncation(&value.render(), "not be 0 or 1"));
    }

    // Row 6. Only the six single-field intervals, and only from an exact
    // source; `numeric_pairing_is_supported` refuses the rest at bind time, so
    // reaching here with one of those means a caller went round that gate.
    if let Some(field) = single_field_interval_code(sql_type) {
        return interval_from_exact(
            value.as_exact(sql_type)?,
            field,
            interval_precision,
            sql_type,
        );
    }

    Err(unsupported_target(sql_type))
}

/// Row 6's conversion, once the target is known to be a single-field interval.
///
/// Reuses the two `ColumnValue` interval variants a backend already returns
/// rather than introducing a third representation: `INTERVAL '5' YEAR` and
/// `IntervalYearMonth { years: 5, months: 0 }` denote the same quantity, and a
/// value core can build but nothing can read back would be worse than one it
/// shares with the read direction.
///
/// The sign rides in the signed field, as it does for a backend-produced value.
fn interval_from_exact(
    literal: DecimalLiteral,
    field: Interval,
    interval_precision: i32,
    sql_type: SqlDataType,
) -> Result<Converted, OdbcError> {
    let text = literal.to_decimal_string();

    // An interval field is a whole number, so a fraction is data the conversion
    // would drop, which is this row's "data truncated". Unlike row 3, there is
    // no footnote permitting a warning instead.
    if !literal.fraction_is_zero() {
        return Err(interval_overflow(&text, sql_type));
    }

    let signed = literal
        .to_integer()
        .ok_or_else(|| interval_overflow(&text, sql_type))?;

    // A leading precision of 0 states that the application declared none,
    // exactly as a `ColumnSize` of 0 does for the character and decimal rows.
    // A precision of `p` admits magnitudes below `10^p`.
    if interval_precision > 0 {
        let limit = u32::try_from(interval_precision)
            .ok()
            .and_then(|p| 10_i128.checked_pow(p))
            .unwrap_or(i128::MAX);
        if signed.unsigned_abs() >= limit.unsigned_abs() {
            return Err(interval_overflow(&text, sql_type));
        }
    }

    // `field` is the target's own interval code, so it is also the precision
    // the produced value carries: a `SQL_INTERVAL_HOUR` parameter is an
    // hour-precision interval, and recording anything else here would let the
    // read direction disagree with the declared type about what was sent.
    let value = match field {
        Interval::Year => ColumnValue::IntervalYearMonth {
            years: narrow_interval_field(signed, &text, sql_type)?,
            months: 0,
            precision: field,
        },
        Interval::Month => ColumnValue::IntervalYearMonth {
            years: 0,
            months: narrow_interval_field(signed, &text, sql_type)?,
            precision: field,
        },
        // The day-time family is one signed total in nanoseconds, so each
        // field is its own scale factor. An overflow here is a value the
        // representation cannot hold, which is the row's "data truncated"
        // rather than a wrap.
        Interval::Day => day_time(signed, NANOS_PER_DAY, field, &text, sql_type)?,
        Interval::Hour => day_time(signed, NANOS_PER_HOUR, field, &text, sql_type)?,
        Interval::Minute => day_time(signed, NANOS_PER_MINUTE, field, &text, sql_type)?,
        Interval::Second => day_time(signed, NANOS_PER_SECOND, field, &text, sql_type)?,
        // `single_field_interval_code` returns only the six above.
        _ => return Err(unsupported_target(sql_type)),
    };
    Ok(Converted::clean(value))
}

/// Narrow a year-month field to the `i32` its variant carries.
fn narrow_interval_field(
    signed: i128,
    text: &str,
    sql_type: SqlDataType,
) -> Result<i32, OdbcError> {
    i32::try_from(signed).map_err(|_| interval_overflow(text, sql_type))
}

/// Scale a day-time field into the single signed nanosecond total its variant
/// carries.
fn day_time(
    signed: i128,
    nanos_per_unit: i128,
    precision: Interval,
    text: &str,
    sql_type: SqlDataType,
) -> Result<ColumnValue, OdbcError> {
    let total = signed
        .checked_mul(nanos_per_unit)
        .ok_or_else(|| interval_overflow(text, sql_type))?;

    // `i128` nanoseconds reach far past what an interval can hold, so the
    // arithmetic not overflowing is no longer evidence that the value is
    // representable. `SQL_DAY_SECOND_STRUCT`'s widest field is a `SQLUINTEGER`
    // count of days, so anything beyond that many days is a value no interval
    // struct can carry and no data source can be told about; it is the row's
    // "data truncated" rather than a total to hand on.
    const MAX: i128 = u32::MAX as i128 * NANOS_PER_DAY;
    if !(-MAX..=MAX).contains(&total) {
        return Err(interval_overflow(text, sql_type));
    }

    Ok(ColumnValue::IntervalDayTime {
        total_nanoseconds: total,
        precision,
    })
}

/// The row's `22015` outcome: "data truncated".
fn interval_overflow(text: &str, sql_type: SqlDataType) -> OdbcError {
    OdbcError::general(
        format!("Parameter value {text} does not fit {sql_type:?}"),
        SqlState::interval_field_overflow(),
    )
}

/// The `SQL_IS_*` subcode of a single-field interval SQL type, or `None`.
///
/// The concise SQL type is `100 + SQL_CODE_*`, so the subcode is recovered by
/// subtracting 100 and converting. That is why `interval_from_raw` earns its
/// keep here rather than six `==` comparisons against the constants: the match
/// below is over a typed enum, as this crate's boundary rule asks.
fn single_field_interval_code(sql_type: SqlDataType) -> Option<Interval> {
    if !is_single_field_interval(sql_type) {
        return None;
    }
    interval_from_raw(sql_type.0 - 100)
}

/// Whether this table converts `c_type` to `sql_type`.
///
/// `SQLBindParameter` calls this and refuses the pairing with `07006` when it
/// is false, for the reason [`crate::binary_convert`] refuses at bind: the
/// pairing is fixed at bind, needs no backend metadata and never depends on the
/// data, so the application fails before running its query.
///
/// It takes **both** types because the table's interval footnote is a statement
/// about the pairing, not about either type alone: an interval target is legal
/// from an exact numeric C type and illegal from `SQL_C_FLOAT` or
/// `SQL_C_DOUBLE`. That is why this is not simply
/// `binary_target_is_supported`'s shape.
pub(crate) fn numeric_pairing_is_supported(c_type: CDataType, sql_type: SqlDataType) -> bool {
    if is_interval_sql_type(sql_type) {
        return is_single_field_interval(sql_type) && is_exact_numeric_c_type(c_type);
    }
    sql_type == SqlDataType::CHAR
        || sql_type == SqlDataType::VARCHAR
        || sql_type == SqlDataType::EXT_LONG_VARCHAR
        || sql_type == SqlDataType::EXT_W_CHAR
        || sql_type == SqlDataType::EXT_W_VARCHAR
        || sql_type == SqlDataType::EXT_W_LONG_VARCHAR
        || sql_type == SqlDataType::DECIMAL
        || sql_type == SqlDataType::NUMERIC
        || sql_type == SqlDataType::EXT_TINY_INT
        || sql_type == SqlDataType::SMALLINT
        || sql_type == SqlDataType::INTEGER
        || sql_type == SqlDataType::EXT_BIG_INT
        || sql_type == SqlDataType::REAL
        || sql_type == SqlDataType::FLOAT
        || sql_type == SqlDataType::DOUBLE
        || sql_type == SqlDataType::EXT_BIT
}

/// The table's "exact numeric" C types, which its interval footnote names.
///
/// Everything this table accepts as a source except the two approximate ones,
/// so it is stated as the complement rather than as a second list that could
/// drift from [`is_numeric_c_type`].
fn is_exact_numeric_c_type(c_type: CDataType) -> bool {
    is_numeric_c_type(c_type) && !matches!(c_type, CDataType::Float | CDataType::Double)
}

/// Whether a C type is one of this table's fourteen numeric sources.
///
/// Eleven variants cover fourteen spec types, because the three deprecated
/// unsuffixed spellings are normalised at the boundary rather than carried as
/// their own variants: `c_data_type_from_raw` maps `SQL_C_LONG` (4) to
/// [`CDataType::SLong`], `SQL_C_SHORT` (5) to [`CDataType::SShort`] and
/// `SQL_C_TINYINT` (-6) to [`CDataType::STinyInt`]. `odbc-sys` has no variant
/// for any of the three; that is a gap in the binding, not in the ABI this
/// crate accepts.
///
/// `SQL_C_BIT` is deliberately absent for a different reason: it has its own
/// *C to SQL: Bit* table. `SQL_BIT` is one of this table's *targets*.
pub(crate) fn is_numeric_c_type(c_type: CDataType) -> bool {
    matches!(
        c_type,
        CDataType::STinyInt
            | CDataType::UTinyInt
            | CDataType::SShort
            | CDataType::UShort
            | CDataType::SLong
            | CDataType::ULong
            | CDataType::SBigInt
            | CDataType::UBigInt
            | CDataType::Float
            | CDataType::Double
            | CDataType::Numeric
    )
}

/// The row's `22003` outcome: "data converted with truncation of whole digits".
fn out_of_range(text: &str, sql_type: SqlDataType) -> OdbcError {
    OdbcError::general(
        format!("Parameter value {text} does not fit {sql_type:?}"),
        SqlState::numeric_value_out_of_range(),
    )
}

/// Footnote [b]'s optional warning.
///
/// An [`OdbcError`] because that is the crate's diagnostic carrier, not because
/// the call failed: `OdbcError::sql_return` maps `01S07` to
/// `SQL_SUCCESS_WITH_INFO`, and the value travels alongside it in
/// [`Converted::warning`].
fn fractional_truncation(text: &str, sql_type: SqlDataType) -> OdbcError {
    OdbcError::general(
        format!("Parameter value {text} lost fractional digits converting to {sql_type:?}"),
        SqlState::fractional_truncation(),
    )
}

/// The four exact integer targets of row 3, and the width each admits.
enum IntegerTarget {
    TinyInt,
    SmallInt,
    Integer,
    BigInt,
}

impl IntegerTarget {
    fn of(sql_type: SqlDataType) -> Option<Self> {
        match sql_type {
            SqlDataType::EXT_TINY_INT => Some(Self::TinyInt),
            SqlDataType::SMALLINT => Some(Self::SmallInt),
            SqlDataType::INTEGER => Some(Self::Integer),
            SqlDataType::EXT_BIG_INT => Some(Self::BigInt),
            _ => None,
        }
    }

    /// Narrow to the target's width, or `None` if whole digits would be lost.
    fn narrow(&self, v: i128) -> Option<ColumnValue> {
        match self {
            Self::TinyInt => i8::try_from(v).ok().map(ColumnValue::I8),
            Self::SmallInt => i16::try_from(v).ok().map(ColumnValue::I16),
            Self::Integer => i32::try_from(v).ok().map(ColumnValue::I32),
            Self::BigInt => i64::try_from(v).ok().map(ColumnValue::I64),
        }
    }
}

impl NumericParam {
    /// The value as an exact literal.
    ///
    /// A non-finite `f64` has no exact form, and none of the targets that call
    /// this can hold one, so it is the row's out-of-range case. `is_finite`
    /// rather than a pair of bound comparisons, because NaN compares false
    /// against every bound and would otherwise pass.
    ///
    /// **That arm is redundant**, and a mutation check confirms it: deleting it
    /// leaves every test passing, because
    /// [`parse_numeric_literal`] rejects `inf` and `NaN` too, neither being a
    /// *numeric-literal*, so the fallback below answers `22003` regardless. It
    /// is kept because the two rejections are for different reasons and only
    /// one of them is this table's: a non-finite value is out of the target's
    /// range, which is what the spec row says, rather than a string that failed
    /// to parse. Stating the row's own reason where the row applies keeps the
    /// behaviour from depending on another module's strictness.
    fn as_exact(&self, sql_type: SqlDataType) -> Result<DecimalLiteral, OdbcError> {
        match self {
            NumericParam::Exact(literal) => Ok(literal.clone()),
            NumericParam::Approx { value, .. } if !value.is_finite() => {
                Err(out_of_range(&self.render(), sql_type))
            }
            NumericParam::Approx { .. } => {
                let text = self.render();
                parse_numeric_literal(&text).ok_or_else(|| out_of_range(&text, sql_type))
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::param_convert::parse_numeric_literal;
    use crate::types::sql_state;
    use crate::types::{
        SQL_INTERVAL_DAY, SQL_INTERVAL_DAY_TO_HOUR, SQL_INTERVAL_DAY_TO_SECOND, SQL_INTERVAL_HOUR,
        SQL_INTERVAL_MINUTE, SQL_INTERVAL_MINUTE_TO_SECOND, SQL_INTERVAL_MONTH,
        SQL_INTERVAL_YEAR_TO_MONTH,
    };

    fn exact(text: &str) -> NumericParam {
        NumericParam::Exact(parse_numeric_literal(text).expect("a numeric literal"))
    }

    fn convert(
        v: NumericParam,
        sql_type: SqlDataType,
        col_size: ULen,
    ) -> Result<Converted, OdbcError> {
        numeric_to_sql_type(v, sql_type, col_size, 0, 0)
    }

    fn state_of(result: Result<Converted, OdbcError>) -> String {
        result
            .err()
            .expect("expected an error")
            .sqlstate()
            .as_str()
            .to_owned()
    }

    // row 1: narrow character targets ------------------------------------

    #[test]
    fn a_number_that_fits_a_varchar_is_rendered_as_a_string() {
        let out = convert(exact("3.14"), SqlDataType::VARCHAR, 10).expect("four characters fit");
        assert_eq!(out.value, ColumnValue::String("3.14".to_owned()));
        assert!(out.warning.is_none());
    }

    #[test]
    fn a_number_longer_than_the_declared_varchar_is_22001() {
        assert_eq!(
            state_of(convert(exact("3.14"), SqlDataType::VARCHAR, 3)),
            sql_state::STRING_DATA_RIGHT_TRUNCATION
        );
    }

    #[test]
    fn a_zero_column_size_disables_the_character_check() {
        assert!(convert(exact("123456789"), SqlDataType::CHAR, 0).is_ok());
    }

    /// The row counts "number of digits ... including the minus sign, decimal
    /// point, and exponent", so the sign is part of the length.
    #[test]
    fn the_minus_sign_counts_toward_the_declared_size() {
        assert_eq!(
            state_of(convert(exact("-1234"), SqlDataType::VARCHAR, 4)),
            sql_state::STRING_DATA_RIGHT_TRUNCATION
        );
        assert!(convert(exact("-1234"), SqlDataType::VARCHAR, 5).is_ok());
    }

    #[test]
    fn a_long_varchar_target_is_checked_like_a_varchar() {
        assert_eq!(
            state_of(convert(exact("12345"), SqlDataType::EXT_LONG_VARCHAR, 4)),
            sql_state::STRING_DATA_RIGHT_TRUNCATION
        );
    }

    // row 2: wide character targets --------------------------------------

    #[test]
    fn a_wide_character_target_counts_utf16_code_units() {
        let out = convert(exact("42"), SqlDataType::EXT_W_VARCHAR, 2).expect("two code units fit");
        assert_eq!(out.value, ColumnValue::String("42".to_owned()));
    }

    #[test]
    fn a_number_longer_than_the_declared_wvarchar_is_22001() {
        assert_eq!(
            state_of(convert(exact("12345"), SqlDataType::EXT_W_VARCHAR, 4)),
            sql_state::STRING_DATA_RIGHT_TRUNCATION
        );
    }

    // rendering: the source's own precision ------------------------------

    /// A `SQL_C_FLOAT` widened to `f64` prints as 1.1499999761581421. Rendering
    /// at the source's precision is what keeps a `VARCHAR(4)` bind working.
    #[test]
    fn a_single_precision_source_renders_at_single_precision() {
        let out = numeric_to_sql_type(
            NumericParam::Approx {
                value: f64::from(1.15_f32),
                single: true,
            },
            SqlDataType::VARCHAR,
            4,
            0,
            0,
        )
        .expect("1.15 is four characters");
        assert_eq!(out.value, ColumnValue::String("1.15".to_owned()));
    }

    /// The same value read as `SQL_C_DOUBLE` really is the longer number, and
    /// is reported as too long rather than quietly shortened.
    #[test]
    fn a_double_precision_source_renders_every_digit_it_has() {
        assert_eq!(
            state_of(numeric_to_sql_type(
                NumericParam::Approx {
                    value: f64::from(1.15_f32),
                    single: false,
                },
                SqlDataType::VARCHAR,
                4,
                0,
                0,
            )),
            sql_state::STRING_DATA_RIGHT_TRUNCATION
        );
    }

    // row 3: exact numeric targets ---------------------------------------

    #[test]
    fn an_integer_that_fits_the_target_converts() {
        let out = convert(exact("42"), SqlDataType::INTEGER, 0).expect("42 fits an INTEGER");
        assert_eq!(out.value, ColumnValue::I32(42));
        assert!(out.warning.is_none());
    }

    #[test]
    fn each_integer_target_gets_its_own_width() {
        assert_eq!(
            convert(exact("7"), SqlDataType::EXT_TINY_INT, 0)
                .expect("7")
                .value,
            ColumnValue::I8(7)
        );
        assert_eq!(
            convert(exact("7"), SqlDataType::SMALLINT, 0)
                .expect("7")
                .value,
            ColumnValue::I16(7)
        );
        assert_eq!(
            convert(exact("7"), SqlDataType::EXT_BIG_INT, 0)
                .expect("7")
                .value,
            ColumnValue::I64(7)
        );
    }

    #[test]
    fn an_integer_beyond_the_target_is_22003() {
        assert_eq!(
            state_of(convert(exact("40000"), SqlDataType::SMALLINT, 0)),
            sql_state::NUMERIC_VALUE_OUT_OF_RANGE
        );
        assert_eq!(
            state_of(convert(exact("300"), SqlDataType::EXT_TINY_INT, 0)),
            sql_state::NUMERIC_VALUE_OUT_OF_RANGE
        );
    }

    /// A range test, not a digit count: `SMALLINT` admits five-digit 32767 and
    /// rejects five-digit 40000. The two halves of this one spec row therefore
    /// need two different checks.
    #[test]
    fn the_integer_test_is_a_range_not_a_digit_count() {
        assert!(convert(exact("32767"), SqlDataType::SMALLINT, 0).is_ok());
        assert_eq!(
            state_of(convert(exact("40000"), SqlDataType::SMALLINT, 0)),
            sql_state::NUMERIC_VALUE_OUT_OF_RANGE
        );
    }

    /// The row's "n/a" case with footnote [b] taken: the value is still sent,
    /// truncated toward zero, and a warning accompanies it.
    #[test]
    fn a_fractional_part_truncates_with_an_01s07_warning() {
        let out =
            convert(exact("3.7"), SqlDataType::INTEGER, 0).expect("truncation is not an error");
        assert_eq!(out.value, ColumnValue::I32(3));
        assert_eq!(
            out.warning.expect("a warning").sqlstate().as_str(),
            sql_state::FRACTIONAL_TRUNCATION
        );
    }

    #[test]
    fn truncation_toward_zero_keeps_a_negative_value_negative() {
        let out = convert(exact("-3.7"), SqlDataType::INTEGER, 0).expect("still not an error");
        assert_eq!(out.value, ColumnValue::I32(-3));
        assert!(out.warning.is_some());
    }

    #[test]
    fn a_zero_fraction_raises_no_warning() {
        let out = convert(exact("3.0"), SqlDataType::INTEGER, 0).expect("3.0 is an integer");
        assert_eq!(out.value, ColumnValue::I32(3));
        assert!(out.warning.is_none());
    }

    /// Whole-digit loss outranks the fractional warning: the value cannot be
    /// sent at all, so 22003 wins and no 01S07 is raised.
    #[test]
    fn whole_digit_loss_outranks_the_fractional_warning() {
        assert_eq!(
            state_of(convert(exact("40000.5"), SqlDataType::SMALLINT, 0)),
            sql_state::NUMERIC_VALUE_OUT_OF_RANGE
        );
    }

    // row 3, the decimal half --------------------------------------------

    #[test]
    fn a_decimal_target_uses_the_declared_precision_and_scale() {
        // DECIMAL(5,2) leaves three whole digits.
        let out = numeric_to_sql_type(exact("123.45"), SqlDataType::DECIMAL, 5, 2, 0)
            .expect("three whole digits fit");
        assert_eq!(out.value, ColumnValue::Decimal("123.45".to_owned()));
        assert_eq!(
            state_of(numeric_to_sql_type(
                exact("1234.5"),
                SqlDataType::DECIMAL,
                5,
                2,
                0
            )),
            sql_state::NUMERIC_VALUE_OUT_OF_RANGE
        );
    }

    /// The character table answers 22001 here and refuses. This row does not:
    /// fractional truncation is its "n/a" case, so the value is converted to
    /// the declared scale and sent, with the optional warning.
    #[test]
    fn a_decimal_target_truncates_the_fraction_rather_than_refusing_it() {
        let out = numeric_to_sql_type(exact("1.234"), SqlDataType::NUMERIC, 5, 2, 0)
            .expect("fractional truncation is not an error here");
        assert_eq!(out.value, ColumnValue::Decimal("1.23".to_owned()));
        assert_eq!(
            out.warning.expect("a warning").sqlstate().as_str(),
            sql_state::FRACTIONAL_TRUNCATION
        );
    }

    #[test]
    fn a_decimal_that_fits_exactly_raises_no_warning() {
        let out = numeric_to_sql_type(exact("1.20"), SqlDataType::DECIMAL, 5, 2, 0)
            .expect("trailing zeros lose nothing");
        assert!(out.warning.is_none());
    }

    #[test]
    fn a_zero_column_size_disables_the_decimal_check() {
        assert!(numeric_to_sql_type(exact("123456789.123"), SqlDataType::DECIMAL, 0, 0, 0).is_ok());
    }

    // non-finite sources against exact targets ---------------------------

    #[test]
    fn a_non_finite_value_cannot_reach_an_exact_target() {
        for target in [
            SqlDataType::INTEGER,
            SqlDataType::EXT_BIG_INT,
            SqlDataType::DECIMAL,
        ] {
            for value in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
                assert_eq!(
                    state_of(numeric_to_sql_type(
                        NumericParam::Approx {
                            value,
                            single: false
                        },
                        target,
                        0,
                        0,
                        0
                    )),
                    sql_state::NUMERIC_VALUE_OUT_OF_RANGE,
                    "{value} -> {target:?}"
                );
            }
        }
    }

    // row 4: approximate numeric targets ---------------------------------

    #[test]
    fn a_value_within_the_float_range_converts() {
        assert_eq!(
            convert(exact("1.5"), SqlDataType::REAL, 0)
                .expect("1.5 fits a REAL")
                .value,
            ColumnValue::F32(1.5)
        );
        assert_eq!(
            convert(exact("1.5"), SqlDataType::DOUBLE, 0)
                .expect("1.5 fits a DOUBLE")
                .value,
            ColumnValue::F64(1.5)
        );
        assert_eq!(
            convert(exact("1.5"), SqlDataType::FLOAT, 0)
                .expect("SQL_FLOAT is the 64-bit one")
                .value,
            ColumnValue::F64(1.5)
        );
    }

    #[test]
    fn a_value_beyond_the_real_range_is_22003() {
        assert_eq!(
            state_of(convert(exact("1e300"), SqlDataType::REAL, 0)),
            sql_state::NUMERIC_VALUE_OUT_OF_RANGE
        );
        assert_eq!(
            state_of(convert(exact("-1e300"), SqlDataType::REAL, 0)),
            sql_state::NUMERIC_VALUE_OUT_OF_RANGE
        );
        // The same value is comfortably inside a DOUBLE.
        assert!(convert(exact("1e300"), SqlDataType::DOUBLE, 0).is_ok());
    }

    /// Row 4's test is whether the target can represent the value, and an
    /// IEEE-754 float represents both infinities and NaN. This is the one place
    /// in the table where a non-finite value is accepted.
    #[test]
    fn a_float_target_accepts_non_finite_values() {
        for target in [SqlDataType::REAL, SqlDataType::DOUBLE] {
            for value in [f64::INFINITY, f64::NEG_INFINITY] {
                assert!(
                    numeric_to_sql_type(
                        NumericParam::Approx {
                            value,
                            single: false
                        },
                        target,
                        0,
                        0,
                        0
                    )
                    .is_ok(),
                    "{value} -> {target:?}"
                );
            }
        }
        let out = numeric_to_sql_type(
            NumericParam::Approx {
                value: f64::NAN,
                single: false,
            },
            SqlDataType::DOUBLE,
            0,
            0,
            0,
        )
        .expect("NaN is representable in an f64");
        assert!(matches!(out.value, ColumnValue::F64(v) if v.is_nan()));
    }

    // row 5: SQL_BIT -----------------------------------------------------

    #[test]
    fn zero_and_one_reach_a_bit_target() {
        assert_eq!(
            convert(exact("0"), SqlDataType::EXT_BIT, 0)
                .expect("0")
                .value,
            ColumnValue::Bool(false)
        );
        assert_eq!(
            convert(exact("1"), SqlDataType::EXT_BIT, 0)
                .expect("1")
                .value,
            ColumnValue::Bool(true)
        );
    }

    /// "Data is greater than 0, less than 2, and not equal to 1" is 22001, which
    /// is this row's own answer and not the truncation state it resembles.
    #[test]
    fn a_fraction_between_zero_and_two_is_22001_for_a_bit() {
        assert_eq!(
            state_of(convert(exact("0.5"), SqlDataType::EXT_BIT, 0)),
            sql_state::STRING_DATA_RIGHT_TRUNCATION
        );
        assert_eq!(
            state_of(convert(exact("1.5"), SqlDataType::EXT_BIT, 0)),
            sql_state::STRING_DATA_RIGHT_TRUNCATION
        );
    }

    #[test]
    fn a_value_outside_zero_to_two_is_22003_for_a_bit() {
        assert_eq!(
            state_of(convert(exact("-1"), SqlDataType::EXT_BIT, 0)),
            sql_state::NUMERIC_VALUE_OUT_OF_RANGE
        );
        assert_eq!(
            state_of(convert(exact("2"), SqlDataType::EXT_BIT, 0)),
            sql_state::NUMERIC_VALUE_OUT_OF_RANGE
        );
        // The boundary: 2 is out, everything below it is in.
        assert_eq!(
            state_of(convert(exact("1.999"), SqlDataType::EXT_BIT, 0)),
            sql_state::STRING_DATA_RIGHT_TRUNCATION
        );
    }

    #[test]
    fn a_non_finite_value_cannot_reach_a_bit_target() {
        for value in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
            assert_eq!(
                state_of(numeric_to_sql_type(
                    NumericParam::Approx {
                        value,
                        single: false
                    },
                    SqlDataType::EXT_BIT,
                    0,
                    0,
                    0
                )),
                sql_state::NUMERIC_VALUE_OUT_OF_RANGE,
                "{value}"
            );
        }
    }

    // row 6: intervals ---------------------------------------------------

    /// A year-month interval reuses the variant a backend already returns, so
    /// nothing downstream has to learn a new shape. `INTERVAL '5' YEAR` and
    /// `IntervalYearMonth { years: 5, months: 0 }` denote the same quantity.
    #[test]
    fn a_year_interval_becomes_years_with_no_months() {
        let out = numeric_to_sql_type(exact("5"), SQL_INTERVAL_YEAR, 0, 0, 2)
            .expect("5 fits a two-digit leading precision");
        assert_eq!(
            out.value,
            ColumnValue::IntervalYearMonth {
                years: 5,
                months: 0,
                precision: Interval::Year,
            }
        );
        assert!(out.warning.is_none());
    }

    #[test]
    fn a_month_interval_becomes_months_with_no_years() {
        let out = numeric_to_sql_type(exact("18"), SQL_INTERVAL_MONTH, 0, 0, 2).expect("18 months");
        // Not normalised into years: the variant documents `months` as "not
        // normalised into `years`", and 18 months is what the application said.
        assert_eq!(
            out.value,
            ColumnValue::IntervalYearMonth {
                years: 0,
                months: 18,
                precision: Interval::Month,
            }
        );
    }

    #[test]
    fn a_negative_interval_keeps_its_sign() {
        assert_eq!(
            numeric_to_sql_type(exact("-5"), SQL_INTERVAL_YEAR, 0, 0, 2)
                .expect("-5")
                .value,
            ColumnValue::IntervalYearMonth {
                years: -5,
                months: 0,
                precision: Interval::Year,
            }
        );
        assert_eq!(
            numeric_to_sql_type(exact("-5"), SQL_INTERVAL_HOUR, 0, 0, 2)
                .expect("-5")
                .value,
            ColumnValue::IntervalDayTime {
                total_nanoseconds: -5 * NANOS_PER_HOUR,
                precision: Interval::Hour,
            }
        );
    }

    #[test]
    fn each_day_time_interval_scales_to_nanoseconds() {
        for (target, expected, precision) in [
            (SQL_INTERVAL_DAY, 3 * NANOS_PER_DAY, Interval::Day),
            (SQL_INTERVAL_HOUR, 3 * NANOS_PER_HOUR, Interval::Hour),
            (SQL_INTERVAL_MINUTE, 3 * NANOS_PER_MINUTE, Interval::Minute),
            (SQL_INTERVAL_SECOND, 3 * NANOS_PER_SECOND, Interval::Second),
        ] {
            assert_eq!(
                numeric_to_sql_type(exact("3"), target, 0, 0, 2)
                    .expect("3 fits")
                    .value,
                ColumnValue::IntervalDayTime {
                    total_nanoseconds: expected,
                    precision,
                },
                "{target:?}"
            );
        }
    }

    #[test]
    fn a_value_beyond_the_leading_precision_is_22015() {
        assert_eq!(
            state_of(numeric_to_sql_type(
                exact("100"),
                SQL_INTERVAL_YEAR,
                0,
                0,
                2
            )),
            sql_state::INTERVAL_FIELD_OVERFLOW
        );
        assert!(numeric_to_sql_type(exact("99"), SQL_INTERVAL_YEAR, 0, 0, 2).is_ok());
    }

    /// A leading precision of 0 means the application declared none, as a
    /// `ColumnSize` of 0 does elsewhere in this family.
    #[test]
    fn a_zero_leading_precision_disables_the_interval_check() {
        assert!(numeric_to_sql_type(exact("100000"), SQL_INTERVAL_YEAR, 0, 0, 0).is_ok());
    }

    /// An interval field is a whole number, so a fraction is data the
    /// conversion would drop, which is this row's "data truncated".
    #[test]
    fn a_fractional_value_cannot_be_an_interval_field() {
        assert_eq!(
            state_of(numeric_to_sql_type(
                exact("1.5"),
                SQL_INTERVAL_YEAR,
                0,
                0,
                2
            )),
            sql_state::INTERVAL_FIELD_OVERFLOW
        );
    }

    #[test]
    fn an_interval_too_large_to_scale_is_22015_rather_than_wrapping() {
        assert_eq!(
            state_of(numeric_to_sql_type(
                exact("99999999999999999999"),
                SQL_INTERVAL_DAY,
                0,
                0,
                0
            )),
            sql_state::INTERVAL_FIELD_OVERFLOW
        );
    }

    // the pairing gate ---------------------------------------------------

    #[test]
    fn an_approximate_source_cannot_reach_any_interval() {
        assert!(!numeric_pairing_is_supported(
            CDataType::Double,
            SQL_INTERVAL_YEAR
        ));
        assert!(!numeric_pairing_is_supported(
            CDataType::Float,
            SQL_INTERVAL_YEAR
        ));
        assert!(numeric_pairing_is_supported(
            CDataType::SLong,
            SQL_INTERVAL_YEAR
        ));
        assert!(numeric_pairing_is_supported(
            CDataType::Numeric,
            SQL_INTERVAL_YEAR
        ));
    }

    #[test]
    fn a_multi_field_interval_is_never_supported() {
        for target in [
            SQL_INTERVAL_YEAR_TO_MONTH,
            SQL_INTERVAL_DAY_TO_HOUR,
            SQL_INTERVAL_DAY_TO_SECOND,
            SQL_INTERVAL_MINUTE_TO_SECOND,
        ] {
            assert!(
                !numeric_pairing_is_supported(CDataType::SLong, target),
                "{target:?}"
            );
        }
    }

    #[test]
    fn a_target_absent_from_the_table_is_not_supported() {
        assert!(!numeric_pairing_is_supported(
            CDataType::SLong,
            SqlDataType::EXT_GUID
        ));
        assert!(!numeric_pairing_is_supported(
            CDataType::SLong,
            SqlDataType(4242)
        ));
    }

    #[test]
    fn every_ordinary_target_is_supported_from_every_numeric_source() {
        for c in [CDataType::SLong, CDataType::Double, CDataType::Numeric] {
            for t in [
                SqlDataType::CHAR,
                SqlDataType::VARCHAR,
                SqlDataType::EXT_W_VARCHAR,
                SqlDataType::DECIMAL,
                SqlDataType::NUMERIC,
                SqlDataType::EXT_TINY_INT,
                SqlDataType::SMALLINT,
                SqlDataType::INTEGER,
                SqlDataType::EXT_BIG_INT,
                SqlDataType::REAL,
                SqlDataType::FLOAT,
                SqlDataType::DOUBLE,
                SqlDataType::EXT_BIT,
            ] {
                assert!(numeric_pairing_is_supported(c, t), "{c:?} -> {t:?}");
            }
        }
    }

    /// `SQL_C_BIT` has its own table, so it is not one of this one's sources
    /// even though `SQL_BIT` is one of its targets.
    #[test]
    fn the_numeric_source_list_is_the_tables_own() {
        for c in [
            CDataType::STinyInt,
            CDataType::UTinyInt,
            CDataType::SShort,
            CDataType::UShort,
            CDataType::SLong,
            CDataType::ULong,
            CDataType::SBigInt,
            CDataType::UBigInt,
            CDataType::Float,
            CDataType::Double,
            CDataType::Numeric,
        ] {
            assert!(is_numeric_c_type(c), "{c:?}");
        }
        assert!(!is_numeric_c_type(CDataType::Bit));
        assert!(!is_numeric_c_type(CDataType::Char));
        assert!(!is_numeric_c_type(CDataType::Binary));
    }

    // targets this table does not convert to -----------------------------

    #[test]
    fn a_target_this_table_does_not_convert_to_is_07006() {
        assert_eq!(
            state_of(convert(exact("1"), SqlDataType::EXT_GUID, 0)),
            sql_state::RESTRICTED_DATA_TYPE_ATTRIBUTE_VIOLATION
        );
    }
}

#[cfg(test)]
mod proptest_numeric_convert {
    use super::*;
    use proptest::prelude::*;

    /// How a bound numeric parameter was supplied, before it is canonicalised.
    ///
    /// The strategies generate this rather than a [`NumericParam`] directly,
    /// because proptest has to be able to print a failing case and
    /// `NumericParam` carries no `Debug`. Deriving one on it would be the
    /// smaller change here and the wrong one there: this type holds the *value*
    /// of a bound parameter, and a `Debug` impl is how such a value ends up
    /// interpolated into a log line by someone who was only trying to trace a
    /// conversion.
    #[derive(Debug, Clone)]
    enum ParamSpec {
        /// Every integer C type.
        Integer(i128),
        /// `SQL_C_NUMERIC`, which arrives as the text its struct renders to.
        Text(String),
        /// `SQL_C_FLOAT` when `single`, `SQL_C_DOUBLE` otherwise.
        Approx { value: f64, single: bool },
    }

    impl ParamSpec {
        /// `None` where the ODBC path would have raised a diagnostic instead of
        /// producing a parameter, which is only the unparseable text case.
        fn build(&self) -> Option<NumericParam> {
            match self {
                ParamSpec::Integer(value) => Some(NumericParam::exact_integer(*value)),
                ParamSpec::Text(text) => NumericParam::exact_text(text),
                ParamSpec::Approx { value, single } => Some(NumericParam::approx(*value, *single)),
            }
        }
    }

    /// Every shape a bound numeric parameter can arrive in.
    ///
    /// The float arm carries NaN and both infinities on purpose. They are the
    /// values row 4 is explicitly allowed to accept and every other row has to
    /// refuse, and they are also the values that compare false against every
    /// bound, so a range test written as a pair of comparisons rather than an
    /// `is_finite` check lets them through.
    fn param_spec() -> impl Strategy<Value = ParamSpec> {
        prop_oneof![
            any::<i128>().prop_map(ParamSpec::Integer),
            any::<i64>().prop_map(|v| ParamSpec::Integer(i128::from(v))),
            "-?[0-9]{1,30}(\\.[0-9]{0,20})?([eE]-?[0-9]{1,5})?".prop_map(ParamSpec::Text),
            (any::<f64>(), any::<bool>())
                .prop_map(|(value, single)| ParamSpec::Approx { value, single }),
            prop_oneof![
                Just(f64::NAN),
                Just(f64::INFINITY),
                Just(f64::NEG_INFINITY),
                Just(0.0_f64),
                Just(-0.0_f64),
                Just(f64::MIN_POSITIVE),
                Just(f64::MAX),
            ]
            .prop_map(|value| ParamSpec::Approx {
                value,
                single: false
            }),
        ]
    }

    /// SQL type codes, biased onto the ranges this table branches on and left
    /// open elsewhere, so the unsupported-target path is reached too.
    fn sql_type() -> impl Strategy<Value = SqlDataType> {
        prop_oneof![
            (-12_i16..15).prop_map(SqlDataType),
            (88_i16..116).prop_map(SqlDataType),
            any::<i16>().prop_map(SqlDataType),
        ]
    }

    proptest! {
        /// The whole table is total: no combination of value, target type,
        /// column size, scale and interval precision panics.
        ///
        /// All five arguments are the application's. `SQLBindParameter` takes
        /// the last four straight from the caller and does not require them to
        /// agree with each other or with the value, so a scale can be negative,
        /// a column size can be `usize::MAX` and the type code need not be one
        /// this table knows.
        #[test]
        fn numeric_to_sql_type_is_total(
            spec in param_spec(),
            sql_type in sql_type(),
            col_size in prop_oneof![0_usize..40, Just(usize::MAX), any::<usize>()],
            decimal_digits in any::<i16>(),
            interval_precision in any::<i32>(),
        ) {
            let Some(value) = spec.build() else {
                return Ok(());
            };
            let _ = numeric_to_sql_type(value, sql_type, col_size, decimal_digits, interval_precision);
        }

        /// An exact integer reaches its integer target when it fits, and is
        /// refused as out of range when it does not.
        ///
        /// The bounds are written out rather than taken from `try_from`, which
        /// is what the conversion itself uses: an oracle that calls the same
        /// function agrees with it by construction. Nothing is truncated on
        /// this path either, an integer having no fraction to lose, so a
        /// warning here would be a warning the application cannot act on.
        #[test]
        fn an_exact_integer_reaches_its_target_or_is_refused_by_range(
            value in prop_oneof![
                any::<i128>(),
                any::<i64>().prop_map(i128::from),
                any::<i32>().prop_map(i128::from),
                -300_i128..300,
            ],
            which in 0_usize..4,
        ) {
            let (sql_type, low, high) = match which {
                0 => (SqlDataType::EXT_TINY_INT, i128::from(i8::MIN), i128::from(i8::MAX)),
                1 => (SqlDataType::SMALLINT, i128::from(i16::MIN), i128::from(i16::MAX)),
                2 => (SqlDataType::INTEGER, i128::from(i32::MIN), i128::from(i32::MAX)),
                _ => (SqlDataType::EXT_BIG_INT, i128::from(i64::MIN), i128::from(i64::MAX)),
            };

            let converted = numeric_to_sql_type(
                NumericParam::exact_integer(value),
                sql_type,
                0,
                0,
                0,
            );

            let fits = (low..=high).contains(&value);
            prop_assert_eq!(
                converted.is_ok(),
                fits,
                "{} against {:?}",
                value,
                sql_type
            );

            if let Ok(converted) = converted {
                prop_assert!(
                    converted.warning.is_none(),
                    "an integer source has no fraction to truncate"
                );
                let expected = match which {
                    0 => ColumnValue::I8(value as i8),
                    1 => ColumnValue::I16(value as i16),
                    2 => ColumnValue::I32(value as i32),
                    _ => ColumnValue::I64(value as i64),
                };
                prop_assert_eq!(converted.value, expected);
            }
        }

        /// A character target accepts exactly the values whose rendering fits
        /// the declared column size, and hands over that same rendering.
        ///
        /// The length the table checks has to be the length of the text that is
        /// sent, not of some canonical form of the number, which is why the
        /// assertion reads the returned string rather than re-rendering the
        /// value. A declared size of zero means the application declared none.
        #[test]
        fn a_character_target_accepts_exactly_what_fits(
            spec in param_spec(),
            col_size in 0_usize..48,
        ) {
            let Some(value) = spec.build() else {
                return Ok(());
            };
            let rendered = value.render();
            let converted = numeric_to_sql_type(value, SqlDataType::VARCHAR, col_size, 0, 0);

            let fits = col_size == 0 || rendered.chars().count() <= col_size;
            prop_assert_eq!(
                converted.is_ok(),
                fits,
                "{:?} ({} characters) against a declared size of {}",
                rendered,
                rendered.chars().count(),
                col_size
            );

            if let Ok(converted) = converted {
                prop_assert_eq!(converted.value, ColumnValue::String(rendered));
            }
        }

        /// `exact_text` accepts a string exactly when it is a *numeric-literal*.
        ///
        /// It is the entry point for `SQL_C_NUMERIC`, whose text core renders
        /// itself, so the property that matters is that it is not stricter than
        /// the parser it delegates to and does not panic on text that is not a
        /// number at all.
        #[test]
        fn exact_text_accepts_what_the_parser_accepts(text in "[-+.eE0-9 ]{0,24}") {
            prop_assert_eq!(
                NumericParam::exact_text(&text).is_some(),
                parse_numeric_literal(&text).is_some()
            );
        }
    }
}
