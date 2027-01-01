//! Funciones que se pueden llamar, con lo que reciben.

/// Detrás de qué se escribe.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Owner {
    Database,
    Collection,
    /// Lo que devuelven `find` y `aggregate`.
    Cursor,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Method {
    pub name: &'static str,
    /// Separados por comas. Los opcionales acaban en `?`.
    pub arguments: &'static str,
}

impl Method {
    pub fn at_most(&self) -> usize {
        match self.arguments {
            "" => 0,
            arguments => arguments.split(", ").count(),
        }
    }

    pub fn at_least(&self) -> usize {
        let arguments = self.arguments.split(", ");
        arguments
            .filter(|name| !name.is_empty() && !name.ends_with('?'))
            .count()
    }
}

const fn m(name: &'static str, arguments: &'static str) -> Method {
    Method { name, arguments }
}

#[rustfmt::skip]
const DATABASE: &[Method] = &[
    m("adminCommand", "orden"), m("aggregate", "etapas, opciones?"),
    m("createCollection", "nombre, opciones?"),
    m("createView", "nombre, origen, etapas, opciones?"), m("dropDatabase", ""),
    m("getCollection", "nombre"), m("getCollectionInfos", "filtro?"),
    m("getCollectionNames", ""), m("getSiblingDB", "nombre"), m("hello", ""),
    m("runCommand", "orden"), m("serverStatus", ""), m("stats", ""), m("version", ""),
];

#[rustfmt::skip]
const COLLECTION: &[Method] = &[
    m("find", "filtro?, proyección?, opciones?"), m("findOne", "filtro?, proyección?, opciones?"),
    m("aggregate", "etapas, opciones?"), m("countDocuments", "filtro?, opciones?"),
    m("count", "filtro?"), m("distinct", "campo, filtro?"), m("estimatedDocumentCount", ""),
    m("insertOne", "documento"), m("insertMany", "documentos, opciones?"),
    m("updateOne", "filtro, cambios, opciones?"), m("updateMany", "filtro, cambios, opciones?"),
    m("replaceOne", "filtro, documento, opciones?"), m("deleteOne", "filtro, opciones?"),
    m("deleteMany", "filtro, opciones?"), m("findOneAndDelete", "filtro, opciones?"),
    m("findOneAndReplace", "filtro, documento, opciones?"),
    m("findOneAndUpdate", "filtro, cambios, opciones?"), m("createIndex", "campos, opciones?"),
    m("createIndexes", "listas de campos, opciones?"), m("dropIndex", "índice"),
    m("dropIndexes", "índices?"), m("drop", ""), m("getIndexes", ""),
    m("renameCollection", "nombre, sustituir?"), m("stats", ""),
];

#[rustfmt::skip]
const CURSOR: &[Method] = &[
    m("allowDiskUse", "permitir?"), m("batchSize", "documentos"), m("collation", "reglas"),
    m("comment", "texto"), m("count", ""), m("explain", "detalle?"), m("hint", "índice"),
    m("limit", "documentos"), m("max", "claves"), m("maxTimeMS", "milisegundos"),
    m("min", "claves"), m("pretty", ""), m("projection", "campos"), m("skip", "documentos"),
    m("sort", "campos"), m("toArray", ""),
];

pub fn methods(owner: Owner) -> &'static [Method] {
    match owner {
        Owner::Database => DATABASE,
        Owner::Collection => COLLECTION,
        Owner::Cursor => CURSOR,
    }
}

pub fn method(owner: Owner, name: &str) -> Option<&'static Method> {
    methods(owner).iter().find(|method| method.name == name)
}

/// La función a cuyos paréntesis pertenece un nombre, sin saber detrás de qué se escribió.
pub fn any(name: &str) -> Option<&'static Method> {
    let owners = [Owner::Collection, Owner::Database, Owner::Cursor];
    owners.into_iter().find_map(|owner| method(owner, name))
}
