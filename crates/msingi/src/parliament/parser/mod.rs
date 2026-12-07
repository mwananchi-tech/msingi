//! Parsing for Parliament's pages, one module per kind of page: the Hansard
//! listings on parliament.go.ke, the DSpace Hansard repositories, and the
//! committee menus and pages.

pub(super) mod committees;
pub(super) mod listing;
pub(super) mod repository;
