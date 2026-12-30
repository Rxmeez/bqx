//! GoogleSQL vocabulary.
use crate::grid::FxHashMap;
use std::sync::LazyLock;

/// Reserved words: must be quoted to be used as identifiers.
const RESERVED: &str = "ALL AND ANY ARRAY AS ASC ASSERT_ROWS_MODIFIED AT BETWEEN BY CASE CAST COLLATE CONTAINS CREATE CROSS CUBE CURRENT DEFAULT DEFINE DESC DISTINCT ELSE END ENUM ESCAPE EXCEPT EXCLUDE EXISTS EXTRACT FALSE FETCH FOLLOWING FOR FROM FULL GROUP GROUPING GROUPS HASH HAVING IF IGNORE IN INNER INTERSECT INTERVAL INTO IS JOIN LATERAL LEFT LIKE LIMIT LOOKUP MERGE NATURAL NEW NO NOT NULL NULLS OF ON OR ORDER OUTER OVER PARTITION PRECEDING PROTO QUALIFY RANGE RECURSIVE RESPECT RIGHT ROLLUP ROWS SELECT SET SOME STRUCT TABLESAMPLE THEN TO TREAT TRUE UNBOUNDED UNION UNNEST USING WHEN WHERE WINDOW WITH WITHIN";

/// Words that act as keywords but are legal identifiers.
const SOFT: &str = "ADD AGGREGATE ALTER BEGIN BREAK CALL CLONE CLUSTER COLUMN COMMIT CONTINUE COPY CONSTRAINT DATASET DECLARE DELETE DROP ELSEIF EXECUTE EXPORT EXTEND EXTERNAL FOREIGN FUNCTION IMMEDIATE INDEX INSERT ITERATE KEY LANGUAGE LEAVE LOAD LOOP MATCHED MATERIALIZED MODEL OFFSET OPTIONS PIVOT PRIMARY PROCEDURE RAISE RENAME REPEAT REPLACE RETURN RETURNS ROLLBACK SCHEMA SNAPSHOT SYSTEM_TIME TABLE TEMP TEMPORARY TRANSACTION TRUNCATE UNPIVOT UNTIL UPDATE VALUES VIEW WHILE DO";

const TYPES: &str = "INT64 INTEGER INT SMALLINT BIGINT TINYINT BYTEINT FLOAT64 NUMERIC DECIMAL BIGNUMERIC BIGDECIMAL BOOL BOOLEAN STRING BYTES DATE DATETIME TIME TIMESTAMP GEOGRAPHY JSON STRUCT ARRAY INTERVAL RANGE YEAR QUARTER MONTH WEEK ISOWEEK ISOYEAR DAY HOUR MINUTE SECOND MILLISECOND MICROSECOND DAYOFWEEK DAYOFYEAR";

/// Suggested in this order when nothing better matches.
pub const PHRASES: &[&str] = &[
    "SELECT", "FROM", "WHERE", "GROUP BY", "ORDER BY", "LIMIT", "LEFT JOIN", "INNER JOIN", "JOIN", "WITH", "AS", "AND", "OR", "ON", "HAVING", "QUALIFY",
    "DISTINCT", "BETWEEN", "CASE", "WHEN", "THEN", "ELSE", "END", "NOT", "NULL", "IS NULL", "IS NOT NULL", "IN", "LIKE", "DESC", "ASC", "USING",
    "UNION ALL", "UNION DISTINCT", "EXCEPT DISTINCT", "INTERSECT DISTINCT", "CROSS JOIN", "FULL JOIN", "RIGHT JOIN", "UNNEST", "OVER", "PARTITION BY", "ROWS BETWEEN",
    "UNBOUNDED PRECEDING", "CURRENT ROW", "INTERVAL", "EXISTS", "TRUE", "FALSE", "ALL", "EXCEPT", "REPLACE", "OFFSET", "TABLESAMPLE SYSTEM", "PIVOT", "UNPIVOT",
    "WINDOW", "ROLLUP", "FOR SYSTEM_TIME AS OF", "WITH RECURSIVE", "CREATE OR REPLACE TABLE", "CREATE OR REPLACE VIEW", "CREATE TEMP TABLE",
    "INSERT INTO", "UPDATE", "DELETE FROM", "MERGE INTO", "TRUNCATE TABLE", "DROP TABLE", "ALTER TABLE", "DECLARE", "BEGIN", "SET", "CALL",
    "EXTEND", "AGGREGATE", "NULLS LAST", "NULLS FIRST", "WHEN MATCHED THEN", "WHEN NOT MATCHED THEN", "VALUES", "OPTIONS", "CLUSTER BY",
];

/// `(name, arguments, what it does)`.
pub const FUNCTIONS: &[(&str, &str, &str)] = &[
    ("ABS", "x", "Absolute value"),
    ("ANY_VALUE", "expr [HAVING MAX|MIN x]", "Any value from the group"),
    ("APPROX_COUNT_DISTINCT", "expr", "Fast approximate distinct count"),
    ("APPROX_QUANTILES", "expr, number", "Approximate quantile boundaries"),
    ("APPROX_TOP_COUNT", "expr, number", "Approximate most frequent values"),
    ("APPROX_TOP_SUM", "expr, weight, number", "Approximate top values by weight"),
    ("ARRAY_AGG", "[DISTINCT] expr [ORDER BY x] [LIMIT n]", "Collects values into an array"),
    ("ARRAY_CONCAT", "a, b, …", "Joins arrays"),
    ("ARRAY_CONCAT_AGG", "array", "Concatenates arrays across rows"),
    ("ARRAY_LENGTH", "array", "Number of elements"),
    ("ARRAY_REVERSE", "array", "Reverses an array"),
    ("ARRAY_TO_STRING", "array, delimiter", "Joins elements into a string"),
    ("ARRAY", "subquery", "Builds an array from a subquery"),
    ("AVG", "[DISTINCT] x", "Mean of non-null values"),
    ("BIT_COUNT", "x", "Number of set bits"),
    ("BYTE_LENGTH", "value", "Length in bytes"),
    ("CAST", "expr AS type", "Converts, failing on bad input"),
    ("CEIL", "x", "Rounds up"),
    ("CHAR_LENGTH", "s", "Length in characters"),
    ("COALESCE", "a, b, …", "First non-null value"),
    ("CONCAT", "a, b, …", "Joins strings"),
    ("CONTAINS_SUBSTR", "expr, 'text'", "Case-insensitive substring test"),
    ("CORR", "x, y", "Pearson correlation"),
    ("COSINE_DISTANCE", "v1, v2", "Cosine distance between vectors"),
    ("COUNT", "* | [DISTINCT] expr", "Counts rows or non-null values"),
    ("COUNTIF", "condition", "Counts rows where true"),
    ("COVAR_POP", "x, y", "Population covariance"),
    ("COVAR_SAMP", "x, y", "Sample covariance"),
    ("CUME_DIST", "", "Cumulative distribution (window)"),
    ("CURRENT_DATE", "[tz]", "Today"),
    ("CURRENT_DATETIME", "[tz]", "Current civil date and time"),
    ("CURRENT_TIME", "[tz]", "Current civil time"),
    ("CURRENT_TIMESTAMP", "", "Now, as a timestamp"),
    ("DATE", "ts [, tz] | y, m, d", "Extracts or builds a date"),
    ("DATETIME", "ts [, tz]", "Extracts or builds a datetime"),
    ("DATETIME_ADD", "dt, INTERVAL n part", "Adds an interval"),
    ("DATETIME_DIFF", "end, start, part", "Boundaries between datetimes"),
    ("DATETIME_SUB", "dt, INTERVAL n part", "Subtracts an interval"),
    ("DATETIME_TRUNC", "dt, part", "Truncates to a part"),
    ("DATE_ADD", "date, INTERVAL n part", "Adds an interval"),
    ("DATE_BUCKET", "date, INTERVAL n part [, origin]", "Start of the bucket holding date"),
    ("DATE_DIFF", "end, start, part", "Boundaries between dates"),
    ("DATE_FROM_UNIX_DATE", "days", "Date from days since 1970"),
    ("DATE_SUB", "date, INTERVAL n part", "Subtracts an interval"),
    ("DATE_TRUNC", "date, part", "Truncates to week, month, …"),
    ("DENSE_RANK", "", "Rank without gaps (window)"),
    ("DIV", "x, y", "Integer division"),
    ("ENDS_WITH", "s, suffix", "Suffix test"),
    ("ERROR", "'message'", "Raises an error"),
    ("EUCLIDEAN_DISTANCE", "v1, v2", "Euclidean distance between vectors"),
    ("EXP", "x", "e to the power x"),
    ("EXTRACT", "part FROM x", "Pulls out YEAR, DAYOFWEEK, …"),
    ("FARM_FINGERPRINT", "value", "Stable 64-bit hash"),
    ("FIRST_VALUE", "expr [IGNORE NULLS]", "First value in the window"),
    ("FLOOR", "x", "Rounds down"),
    ("FORMAT", "'%s %d', …", "printf-style formatting"),
    ("FORMAT_DATE", "'%Y-%m-%d', date", "Date to text"),
    ("FORMAT_DATETIME", "'%F %T', dt", "Datetime to text"),
    ("FORMAT_TIMESTAMP", "'%F %T', ts [, tz]", "Timestamp to text"),
    ("FROM_BASE64", "s", "Decodes base64"),
    ("FROM_HEX", "s", "Decodes hex"),
    ("GENERATE_ARRAY", "start, end [, step]", "Array of numbers"),
    ("GENERATE_DATE_ARRAY", "start, end [, INTERVAL n part]", "Array of dates"),
    ("GENERATE_TIMESTAMP_ARRAY", "start, end, INTERVAL n part", "Array of timestamps"),
    ("GENERATE_UUID", "", "Random UUID"),
    ("GREATEST", "a, b, …", "Largest argument"),
    ("GROUPING", "expr", "1 when rolled up"),
    ("HLL_COUNT.EXTRACT", "sketch", "Estimate from a sketch"),
    ("HLL_COUNT.INIT", "expr [, precision]", "Builds an HLL++ sketch"),
    ("HLL_COUNT.MERGE", "sketch", "Merges sketches and estimates"),
    ("IEEE_DIVIDE", "x, y", "Division returning inf or NaN"),
    ("IF", "condition, then, else", "Inline conditional"),
    ("IFNULL", "expr, fallback", "Replaces null"),
    ("INITCAP", "s", "Title Case"),
    ("INSTR", "s, sub [, pos [, nth]]", "Position of a substring"),
    ("IS_INF", "x", "True for infinities"),
    ("IS_NAN", "x", "True for NaN"),
    ("JSON_ARRAY", "a, b, …", "Builds a JSON array"),
    ("JSON_EXTRACT_ARRAY", "json, '$.path'", "JSON array to ARRAY"),
    ("JSON_EXTRACT_SCALAR", "json, '$.path'", "Scalar as text (legacy)"),
    ("JSON_KEYS", "json", "Keys of a JSON object"),
    ("JSON_OBJECT", "'key', value, …", "Builds a JSON object"),
    ("JSON_QUERY", "json, '$.path'", "JSON fragment"),
    ("JSON_QUERY_ARRAY", "json, '$.path'", "JSON array to ARRAY"),
    ("JSON_SET", "json, '$.path', value", "Sets a value"),
    ("JSON_TYPE", "json", "Type of the outermost value"),
    ("JSON_VALUE", "json, '$.path'", "Scalar as text"),
    ("JSON_VALUE_ARRAY", "json, '$.path'", "Array of scalars"),
    ("LAG", "expr [, offset [, default]]", "Value from an earlier row"),
    ("LAST_DAY", "date [, part]", "Last day of the period"),
    ("LAST_VALUE", "expr [IGNORE NULLS]", "Last value in the window"),
    ("LAX_INT64", "json", "Lenient JSON to INT64"),
    ("LAX_STRING", "json", "Lenient JSON to STRING"),
    ("LEAD", "expr [, offset [, default]]", "Value from a later row"),
    ("LEAST", "a, b, …", "Smallest argument"),
    ("LEFT", "s, n", "First n characters"),
    ("LENGTH", "s", "Length"),
    ("LN", "x", "Natural logarithm"),
    ("LOG", "x [, base]", "Logarithm"),
    ("LOG10", "x", "Base-10 logarithm"),
    ("LOGICAL_AND", "expr", "True when all are true"),
    ("LOGICAL_OR", "expr", "True when any is true"),
    ("LOWER", "s", "Lower case"),
    ("LPAD", "s, n [, pattern]", "Pads on the left"),
    ("LTRIM", "s [, chars]", "Trims the left"),
    ("MAX", "expr", "Largest value"),
    ("MAX_BY", "x, y", "x from the row with the largest y"),
    ("MD5", "s", "MD5 digest"),
    ("MIN", "expr", "Smallest value"),
    ("MIN_BY", "x, y", "x from the row with the smallest y"),
    ("ML.PREDICT", "MODEL m, TABLE t", "Runs a BigQuery ML model"),
    ("MOD", "x, y", "Remainder"),
    ("NET.HOST", "url", "Host of a URL"),
    ("NET.REG_DOMAIN", "url", "Registered domain of a URL"),
    ("NORMALIZE", "s [, NFC]", "Unicode normalisation"),
    ("NTH_VALUE", "expr, n", "nth value in the window"),
    ("NTILE", "n", "Bucket number (window)"),
    ("NULLIF", "a, b", "Null when equal"),
    ("PARSE_DATE", "'%Y%m%d', s", "Text to date"),
    ("PARSE_DATETIME", "'%F %T', s", "Text to datetime"),
    ("PARSE_JSON", "s", "Text to JSON"),
    ("PARSE_NUMERIC", "s", "Text to NUMERIC"),
    ("PARSE_TIMESTAMP", "'%F %T', s [, tz]", "Text to timestamp"),
    ("PERCENTILE_CONT", "x, 0.5", "Interpolated percentile (window)"),
    ("PERCENTILE_DISC", "x, 0.5", "Discrete percentile (window)"),
    ("PERCENT_RANK", "", "Relative rank (window)"),
    ("POW", "x, y", "Power"),
    ("RAND", "", "Random number in [0, 1)"),
    ("RANGE_BUCKET", "point, boundaries", "Bucket index"),
    ("RANK", "", "Rank with gaps (window)"),
    ("REGEXP_CONTAINS", "s, r'regex'", "Regex test"),
    ("REGEXP_EXTRACT", "s, r'regex' [, pos [, nth]]", "First match"),
    ("REGEXP_EXTRACT_ALL", "s, r'regex'", "All matches"),
    ("REGEXP_INSTR", "s, r'regex'", "Position of a match"),
    ("REGEXP_REPLACE", "s, r'regex', replacement", "Regex replace"),
    ("REPEAT", "s, n", "Repeats text"),
    ("REPLACE", "s, from, to", "Replaces text"),
    ("REVERSE", "s", "Reverses text"),
    ("RIGHT", "s, n", "Last n characters"),
    ("ROUND", "x [, digits]", "Rounds"),
    ("ROW_NUMBER", "", "Sequential number (window)"),
    ("RPAD", "s, n [, pattern]", "Pads on the right"),
    ("RTRIM", "s [, chars]", "Trims the right"),
    ("SAFE_ADD", "x, y", "Null on overflow"),
    ("SAFE_CAST", "expr AS type", "Converts, null on bad input"),
    ("SAFE_DIVIDE", "x, y", "Division, null when y is 0"),
    ("SAFE_MULTIPLY", "x, y", "Null on overflow"),
    ("SEARCH", "data, 'query'", "Full-text search"),
    ("SESSION_USER", "", "Email of the caller"),
    ("SHA256", "s", "SHA-256 digest"),
    ("SIGN", "x", "-1, 0 or 1"),
    ("SOUNDEX", "s", "Phonetic code"),
    ("SPLIT", "s [, delimiter]", "Text to array"),
    ("SQRT", "x", "Square root"),
    ("STARTS_WITH", "s, prefix", "Prefix test"),
    ("STDDEV", "x", "Sample standard deviation"),
    ("STDDEV_POP", "x", "Population standard deviation"),
    ("STRING", "x", "Converts to text"),
    ("STRING_AGG", "[DISTINCT] s [, delimiter] [ORDER BY x]", "Joins text across rows"),
    ("STRPOS", "s, sub", "Position of a substring"),
    ("STRUCT", "expr AS name, …", "Builds a struct"),
    ("ST_DISTANCE", "g1, g2", "Metres between geographies"),
    ("ST_DWITHIN", "g1, g2, metres", "Within a distance"),
    ("ST_GEOGPOINT", "lng, lat", "Builds a point"),
    ("SUBSTR", "s, pos [, len]", "Substring"),
    ("SUM", "[DISTINCT] x", "Total of non-null values"),
    ("TIME", "ts [, tz]", "Extracts or builds a time"),
    ("TIMESTAMP", "x [, tz]", "Converts to a timestamp"),
    ("TIMESTAMP_ADD", "ts, INTERVAL n part", "Adds an interval"),
    ("TIMESTAMP_BUCKET", "ts, INTERVAL n part", "Start of the bucket holding ts"),
    ("TIMESTAMP_DIFF", "end, start, part", "Whole units between"),
    ("TIMESTAMP_MICROS", "n", "Timestamp from microseconds"),
    ("TIMESTAMP_MILLIS", "n", "Timestamp from milliseconds"),
    ("TIMESTAMP_SECONDS", "n", "Timestamp from seconds"),
    ("TIMESTAMP_SUB", "ts, INTERVAL n part", "Subtracts an interval"),
    ("TIMESTAMP_TRUNC", "ts, part [, tz]", "Truncates to a part"),
    ("TIME_DIFF", "end, start, part", "Boundaries between times"),
    ("TIME_TRUNC", "time, part", "Truncates to a part"),
    ("TO_BASE64", "bytes", "Encodes base64"),
    ("TO_HEX", "bytes", "Encodes hex"),
    ("TO_JSON", "expr", "Value to JSON"),
    ("TO_JSON_STRING", "expr [, pretty]", "Value to JSON text"),
    ("TRANSLATE", "s, from, to", "Replaces characters"),
    ("TRIM", "s [, chars]", "Trims both sides"),
    ("TRUNC", "x [, digits]", "Rounds toward zero"),
    ("UNIX_DATE", "date", "Days since 1970"),
    ("UNIX_MICROS", "ts", "Microseconds since 1970"),
    ("UNIX_MILLIS", "ts", "Milliseconds since 1970"),
    ("UNIX_SECONDS", "ts", "Seconds since 1970"),
    ("UNNEST", "array [WITH OFFSET]", "Array to rows"),
    ("UPPER", "s", "Upper case"),
    ("VARIANCE", "x", "Sample variance"),
    ("VECTOR_SEARCH", "TABLE t, 'col', TABLE q, top_k => n", "Nearest neighbours"),
];

const RESERVED_WORD: u8 = 1;
const KEYWORD: u8 = 2;
const TYPE: u8 = 4;
const FUNCTION: u8 = 8;

/// What each known word is.
static WORDS: LazyLock<FxHashMap<&str, u8>> = LazyLock::new(|| {
    let mut m = FxHashMap::default();
    let mut add = |w: &'static str, is: u8| *m.entry(w).or_default() |= is;
    for w in RESERVED.split_whitespace() {
        let generic = ["ARRAY", "RANGE", "STRUCT", "INTERVAL"].contains(&w);
        add(w, if generic { RESERVED_WORD } else { RESERVED_WORD | KEYWORD });
    }
    SOFT.split_whitespace().for_each(|w| add(w, KEYWORD));
    TYPES.split_whitespace().for_each(|w| add(w, TYPE));
    FUNCTIONS.iter().for_each(|f| add(f.0, FUNCTION));
    m
});

/// Upper-cases on the stack: these lookups run for every word on every keystroke.
fn class(w: &str) -> u8 {
    let mut buf = [0u8; 48];
    let Some(b) = buf.get_mut(..w.len()) else { return 0 };
    b.copy_from_slice(w.as_bytes());
    b.make_ascii_uppercase();
    std::str::from_utf8(b).ok().and_then(|u| WORDS.get(u)).copied().unwrap_or(0)
}

/// Keyword, type and function, in one lookup.
pub fn kinds(w: &str) -> (bool, bool, bool) {
    let c = class(w);
    (c & KEYWORD > 0, c & TYPE > 0, c & FUNCTION > 0)
}
pub fn is_reserved(w: &str) -> bool {
    class(w) & RESERVED_WORD > 0
}
pub fn is_keyword(w: &str) -> bool {
    class(w) & KEYWORD > 0
}
pub fn is_function(w: &str) -> bool {
    class(w) & FUNCTION > 0
}

pub fn signature(name: &str) -> Option<&'static (&'static str, &'static str, &'static str)> {
    FUNCTIONS.iter().find(|f| f.0.eq_ignore_ascii_case(name))
}
