/** A portable variable name: letters, digits and underscores, not starting with a digit. */
export const ENV_KEY_PATTERN = /^[A-Za-z_][A-Za-z0-9_]*$/

/** Values made only of these characters are written without quotes by the formatter. */
export const UNQUOTED_ENV_VALUE_PATTERN = /^[A-Za-z0-9_./:@%+,=-]+$/
