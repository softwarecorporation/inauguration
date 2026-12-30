//! Private source nominal identities, independent of runtime layout carriers.
use super::Typ;

pub(crate) const STR: &str = "#rust-source-signature:primitive:str";
pub(crate) const PATH: &str = "#rust-source-signature:std:path:Path";
pub(crate) const PATH_BUF: &str = "#rust-source-signature:std:path:PathBuf";

pub(crate) fn is_path(name: &str) -> bool {
    matches!(name, PATH | PATH_BUF)
}

pub(crate) fn path_view(typ: &Typ) -> bool {
    let Typ::Named(name) = typ else { return false };
    is_path(name)
        || super::rust_references::decode(name).is_some_and(
            |reference| matches!(reference.referent, Typ::Named(name) if is_path(&name)),
        )
}

pub(crate) fn uses_string_storage(name: &str) -> bool {
    name == STR || is_path(name)
}

const NOMINAL: &str = "#rust-source-signature:nominal:";
pub(crate) fn nominal(identity: &str) -> Typ {
    Typ::Named(format!("{NOMINAL}{identity}"))
}
pub(crate) fn nominal_identity(name: &str) -> Option<&str> {
    name.strip_prefix(NOMINAL)
        .filter(|identity| !identity.is_empty())
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn only_nominal_source_tags_expose_a_namespace_identity() {
        let Typ::Named(name) = nominal("a::Record") else {
            panic!()
        };
        assert_eq!(nominal_identity(&name), Some("a::Record"));
        assert_eq!(
            nominal_identity("#rust-source-signature:std:string:String"),
            None
        );
        assert_eq!(
            nominal_identity("#rust-source-signature:primitive:str"),
            None
        );
        assert_eq!(nominal_identity(NOMINAL), None);
        assert_eq!(nominal_identity("Record"), None);
    }
}
