use std::path::PathBuf;

use crate::utils::RegexEq;

/// Rule applied to a Wayland client connection when niri accepts it.
///
/// Matchers see only process fields that exist before the client creates any window, because
/// actions such as the render device are fixed for the lifetime of the connection.
#[derive(knuffel::Decode, Debug, Default, Clone, PartialEq)]
pub struct ClientRule {
    #[knuffel(children(name = "match"))]
    pub matches: Vec<Match>,
    #[knuffel(children(name = "exclude"))]
    pub excludes: Vec<Match>,

    #[knuffel(child, unwrap(argument))]
    pub render_device: Option<PathBuf>,
}

#[derive(knuffel::Decode, Debug, Default, Clone, PartialEq)]
pub struct Match {
    #[knuffel(property, str)]
    pub exe: Option<RegexEq>,
}
