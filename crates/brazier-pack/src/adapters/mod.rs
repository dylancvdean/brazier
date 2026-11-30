//! One module per upstream source. Each reads files already on disk and
//! writes rows in the order it reads them, so builds are reproducible.

pub mod documents;
pub mod geonames;
pub mod rfc;
pub mod tables;
pub mod wikidata;
