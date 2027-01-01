//! Operadores que se conocen, para sugerirlos.

/// Condiciones que se pueden poner al principio de un filtro.
pub const TOP: &[&str] = &[
    "$and",
    "$comment",
    "$expr",
    "$jsonSchema",
    "$nor",
    "$or",
    "$text",
    "$where",
];

/// Condiciones sobre un campo.
#[rustfmt::skip]
pub const QUERY: &[&str] = &[
    "$all", "$bitsAllClear", "$bitsAllSet", "$bitsAnyClear", "$bitsAnySet", "$elemMatch",
    "$eq", "$exists", "$geoIntersects", "$geoWithin", "$gt", "$gte", "$in", "$lt", "$lte",
    "$mod", "$ne", "$near", "$nearSphere", "$nin", "$not", "$options", "$regex", "$size",
    "$type",
];

#[rustfmt::skip]
pub const UPDATE: &[&str] = &[
    "$addToSet", "$bit", "$currentDate", "$inc", "$max", "$min", "$mul", "$pop", "$pull",
    "$pullAll", "$push", "$rename", "$set", "$setOnInsert", "$unset",
];

/// Lo que se escribe dentro de `$push` y `$addToSet`.
pub const PUSH: &[&str] = &["$each", "$position", "$slice", "$sort"];

#[rustfmt::skip]
pub const STAGES: &[&str] = &[
    "$addFields", "$bucket", "$bucketAuto", "$changeStream", "$collStats", "$count",
    "$currentOp", "$densify", "$documents", "$facet", "$fill", "$geoNear", "$graphLookup",
    "$group", "$indexStats", "$limit", "$listSessions", "$lookup", "$match", "$merge", "$out",
    "$project", "$rankFusion", "$redact", "$replaceRoot", "$replaceWith", "$sample", "$search",
    "$searchMeta", "$set", "$setWindowFields", "$skip", "$sort", "$sortByCount", "$unionWith",
    "$unset", "$unwind", "$vectorSearch",
];

#[rustfmt::skip]
pub const ACCUMULATORS: &[&str] = &[
    "$accumulator", "$addToSet", "$avg", "$bottom", "$bottomN", "$count", "$first", "$firstN",
    "$last", "$lastN", "$max", "$maxN", "$median", "$mergeObjects", "$min", "$minN",
    "$percentile", "$push", "$stdDevPop", "$stdDevSamp", "$sum", "$top", "$topN",
];

#[rustfmt::skip]
pub const EXPRESSIONS: &[&str] = &[
    "$abs", "$add", "$allElementsTrue", "$and", "$anyElementTrue", "$arrayElemAt",
    "$arrayToObject", "$avg", "$binarySize", "$bsonSize", "$ceil", "$cmp", "$concat",
    "$concatArrays", "$cond", "$convert", "$dateAdd", "$dateDiff", "$dateFromParts",
    "$dateFromString", "$dateSubtract", "$dateToParts", "$dateToString", "$dateTrunc",
    "$dayOfMonth", "$dayOfWeek", "$dayOfYear", "$divide", "$eq", "$exp", "$filter", "$first",
    "$floor", "$function", "$getField", "$gt", "$gte", "$hour", "$ifNull", "$in",
    "$indexOfArray", "$indexOfBytes", "$indexOfCP", "$isArray", "$isNumber", "$isoDayOfWeek",
    "$isoWeek", "$isoWeekYear", "$last", "$let", "$literal", "$ln", "$log", "$log10", "$lt",
    "$lte", "$ltrim", "$map", "$max", "$mergeObjects", "$meta", "$millisecond", "$min",
    "$minute", "$mod", "$month", "$multiply", "$ne", "$not", "$objectToArray", "$or", "$pow",
    "$rand", "$range", "$reduce", "$regexFind", "$regexFindAll", "$regexMatch", "$replaceAll",
    "$replaceOne", "$reverseArray", "$round", "$rtrim", "$second", "$setDifference",
    "$setEquals", "$setField", "$setIntersection", "$setIsSubset", "$setUnion", "$size",
    "$slice", "$sortArray", "$split", "$sqrt", "$strLenBytes", "$strLenCP", "$strcasecmp",
    "$substrBytes", "$substrCP", "$subtract", "$sum", "$switch", "$toBool", "$toDate",
    "$toDecimal", "$toDouble", "$toInt", "$toLong", "$toLower", "$toObjectId", "$toString",
    "$toUpper", "$trim", "$trunc", "$type", "$unsetField", "$week", "$year", "$zip",
];
