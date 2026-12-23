//! [`DeclaredOdbcVersion`]: which `SQL_ATTR_ODBC_VERSION` the application
//! declared through `SQLSetEnvAttr`.

use crate::types::{SQL_OV_ODBC2, SQL_OV_ODBC3, SQL_OV_ODBC3_80, SqlDataType};

/// The ODBC version an application declared for an environment.
///
/// Core's own type rather than [`odbc_sys::AttrOdbcVersion`], for one reason:
/// `odbc-sys` has no `SQL_OV_ODBC2` variant, since its `attributes.rs` carries
/// `// Not supported by this crate` above a commented-out `SQL_OV_ODBC2 = 2`,
/// and core may not redefine one of its enums. The value
/// has to be storable, because the Driver Manager both sets and reads it: unixODBC
/// forwards `environment->requested_version` verbatim to the driver's
/// `SQLSetEnvAttr` at connect time and then reads it straight back with
/// `SQLGetEnvAttr` to decide how to treat the driver
/// (`DriverManager/SQLConnect.c`).
///
/// Declaring 2.x changes one thing core answers: the datetime codes in the
/// `DATA_TYPE` column of the catalog result sets, through
/// [`Self::catalog_data_type`]. A Driver Manager maps function *arguments* and
/// SQLSTATEs between the versions, and unixODBC drives that from the
/// *application's* requested version rather than from the driver's
/// (`DriverManager/SQLGetDiagRec.c`'s `__get_version`). It does not rewrite the
/// cells of a result set, so that half is the driver's, and Appendix D's
/// "Datetime Data Types" says so: "An ODBC 3.x driver processes the function
/// calls ... according to the setting of the SQL_ATTR_ODBC_VERSION environment
/// attribute."
///
/// The 2.x SQLSTATEs stay the Driver Manager's mapping.
#[allow(
    non_camel_case_types,
    reason = "Odbc3_80 mirrors the spec's SQL_OV_ODBC3_80 and odbc-sys' own variant name"
)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DeclaredOdbcVersion {
    /// `SQL_OV_ODBC2`.
    Odbc2,
    /// `SQL_OV_ODBC3`. The default for a freshly allocated environment.
    Odbc3,
    /// `SQL_OV_ODBC3_80`.
    Odbc3_80,
}

impl DeclaredOdbcVersion {
    /// The `SQL_OV_*` value this version is written as over the C ABI.
    #[must_use]
    pub fn raw(self) -> i32 {
        match self {
            Self::Odbc2 => SQL_OV_ODBC2,
            Self::Odbc3 => SQL_OV_ODBC3,
            Self::Odbc3_80 => SQL_OV_ODBC3_80,
        }
    }

    /// Whether the application declared ODBC 2.x behaviour.
    #[must_use]
    pub fn is_odbc_2(self) -> bool {
        matches!(self, Self::Odbc2)
    }

    /// The `DATA_TYPE` a catalog result set reports for `data_type` to an
    /// application that declared this version.
    ///
    /// Appendix D, "Datetime Data Types": "For SQLColumns, SQLGetTypeInfo,
    /// SQLProcedureColumns, SQLSpecialColumns, and SQLStatistics, if
    /// SQL_ATTR_ODBC_VERSION is set to SQL_OV_ODBC3, the functions return
    /// SQL_TYPE_DATE, SQL_TYPE_TIME, and SQL_TYPE_TIMESTAMP in the DATA_TYPE
    /// field. ... If SQL_ATTR_ODBC_VERSION is set to SQL_OV_ODBC2, then the
    /// functions return SQL_DATE, SQL_TIME, and SQL_TIMESTAMP in the DATA_TYPE
    /// field". Those are 9, 10 and 11, which `odbc-sys` names
    /// [`SqlDataType::DATETIME`], [`SqlDataType::EXT_TIME_OR_INTERVAL`] and
    /// [`SqlDataType::EXT_TIMESTAMP`]. Every other type is the same code in
    /// both versions.
    ///
    /// A backend always declares the 3.x codes; this is the one place they are
    /// translated.
    #[must_use]
    pub fn catalog_data_type(self, data_type: SqlDataType) -> SqlDataType {
        if !self.is_odbc_2() {
            return data_type;
        }
        match data_type {
            SqlDataType::DATE => SqlDataType::DATETIME,
            SqlDataType::TIME => SqlDataType::EXT_TIME_OR_INTERVAL,
            SqlDataType::TIMESTAMP => SqlDataType::EXT_TIMESTAMP,
            other => other,
        }
    }
}
