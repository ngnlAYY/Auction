//! 通过事务端口验证六类命令在 PostgreSQL 18 上的实际行为。

mod fixture;
mod history;
mod lookup;
mod management;
mod occupant_offers;
mod register;
mod sanction_blacklist;
mod termination;
