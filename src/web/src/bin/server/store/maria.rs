// SPDX-License-Identifier: GPL-3.0-or-later
//! One InnoDB transaction per broadcast group. No local shadow log.
use super::{Room, restore};
use mysql::{OptsBuilder, Pool, PoolConstraints, PoolOpts, TxOpts, prelude::Queryable};
use std::{io, time::Duration};

fn config(key: &str) -> io::Result<String> {
    std::env::var(format!("NS_MARIADB_{key}"))
        .ok()
        .filter(|s| !s.is_empty())
        .ok_or_else(|| io::Error::other(format!("missing NS_MARIADB_{key}")))
}

// Never print connection options, credentials or an SQL statement with edit data.
fn failed(error: mysql::Error) -> io::Error {
    let code = match error {
        mysql::Error::MySqlError(e) => e.code,
        _ => 0,
    };
    io::Error::other(format!("MariaDB operation failed (code {code})"))
}

pub(super) fn open() -> io::Result<Pool> {
    let opts = OptsBuilder::new()
        .ip_or_hostname(Some(config("HOSTNAME")?))
        .tcp_port(config("PORT")?.parse().map_err(io::Error::other)?)
        .user(Some(config("USER")?))
        .pass(Some(config("PASSWORD")?))
        .db_name(Some(config("DATABASE")?))
        .prefer_socket(false)
        .tcp_connect_timeout(Some(Duration::from_secs(5)))
        .read_timeout(Some(Duration::from_secs(20)))
        .write_timeout(Some(Duration::from_secs(20)))
        .pool_opts(PoolOpts::default().with_constraints(PoolConstraints::new(0, 8).unwrap()));
    let pool = Pool::new(opts).map_err(failed)?;
    let mut c = pool.get_conn().map_err(failed)?;
    c.query_drop(
        "CREATE TABLE IF NOT EXISTS rc_rooms (
        name VARBINARY(69) PRIMARY KEY, epoch BIGINT UNSIGNED NOT NULL,
        owner_id BIGINT UNSIGNED NOT NULL DEFAULT 0, edits BIGINT UNSIGNED NOT NULL DEFAULT 0
    ) ENGINE=InnoDB",
    )
    .map_err(failed)?;
    c.query_drop(
        "CREATE TABLE IF NOT EXISTS rc_log (
        room VARBINARY(69) NOT NULL, seq BIGINT UNSIGNED NOT NULL, payload MEDIUMBLOB NOT NULL,
        PRIMARY KEY(room, seq), FOREIGN KEY(room) REFERENCES rc_rooms(name) ON DELETE CASCADE
    ) ENGINE=InnoDB",
    )
    .map_err(failed)?;
    c.query_drop(
        "CREATE TABLE IF NOT EXISTS rc_layer_owners (
        room VARBINARY(69) NOT NULL, client_id BIGINT UNSIGNED NOT NULL, traq_id VARBINARY(32) NOT NULL,
        PRIMARY KEY(room, client_id), FOREIGN KEY(room) REFERENCES rc_rooms(name) ON DELETE CASCADE
    ) ENGINE=InnoDB",
    ).map_err(failed)?;
    Ok(pool)
}

pub(super) fn owners(pool: &Pool, name: &str) -> io::Result<Vec<(u64, String)>> {
    pool.get_conn()
        .map_err(failed)?
        .exec(
            "SELECT client_id,traq_id FROM rc_layer_owners WHERE room=?",
            (name,),
        )
        .map_err(failed)
}

pub(super) fn remember(
    pool: &Pool,
    name: &str,
    epoch: u64,
    client: u64,
    user: &str,
) -> io::Result<()> {
    let mut conn = pool.get_conn().map_err(failed)?;
    conn.exec_drop(
        "INSERT INTO rc_layer_owners (room,client_id,traq_id)
         SELECT name,?,? FROM rc_rooms WHERE name=? AND epoch=?
         ON DUPLICATE KEY UPDATE traq_id=VALUES(traq_id)",
        (client, user, name, epoch),
    )
    .map_err(failed)
}

pub(super) fn list(pool: &Pool) -> io::Result<Vec<(String, u64)>> {
    pool.get_conn()
        .map_err(failed)?
        .query("SELECT name, epoch FROM rc_rooms")
        .map_err(failed)
}

pub(super) fn change(pool: &Pool, name: &str, epoch: u64, create: bool) -> io::Result<()> {
    let mut c = pool.get_conn().map_err(failed)?;
    let sql = if create {
        "INSERT INTO rc_rooms (name,epoch) VALUES (?,?)"
    } else {
        "DELETE FROM rc_rooms WHERE name=? AND epoch=?"
    };
    c.exec_drop(sql, (name, epoch)).map_err(failed)?;
    if c.affected_rows() != 1 {
        return Err(io::Error::other("room generation changed"));
    }
    Ok(())
}

pub(super) fn load(pool: &Pool, name: &str) -> io::Result<Room> {
    let mut tx = pool.start_transaction(TxOpts::default()).map_err(failed)?;
    let (epoch, owner, edits): (u64, u64, u64) = tx
        .exec_first(
            "SELECT epoch,owner_id,edits FROM rc_rooms WHERE name=?",
            (name,),
        )
        .map_err(failed)?
        .ok_or_else(|| io::Error::other("room missing"))?;
    let mut room = Room::new();
    room.epoch = epoch;
    room.base_owner = owner;
    for row in tx
        .exec_iter(
            "SELECT seq,payload FROM rc_log WHERE room=? ORDER BY seq",
            (name,),
        )
        .map_err(failed)?
    {
        let (seq, payload): (u64, Vec<u8>) =
            mysql::from_row_opt(row.map_err(failed)?).map_err(io::Error::other)?;
        restore(&mut room, seq, &payload)?;
    }
    if room.history.len() as u64 != edits {
        return Err(io::Error::other("incomplete room log"));
    }
    tx.commit().map_err(failed)?;
    Ok(room)
}

pub(super) fn save<'a>(
    pool: &Pool,
    name: &str,
    epoch: u64,
    owner: u64,
    start: usize,
    end: usize,
    records: impl Iterator<Item = (u64, u8, &'a [u8])>,
) -> io::Result<()> {
    let mut tx = pool.start_transaction(TxOpts::default()).map_err(failed)?;
    // Fence a stale writer across a rolling deployment or name reuse.
    tx.exec_drop(
        "UPDATE rc_rooms SET edits=?, owner_id=? WHERE name=? AND epoch=? AND edits=?",
        (end, owner, name, epoch, start),
    )
    .map_err(failed)?;
    if tx.affected_rows() != 1 {
        return Err(io::Error::other("stale room writer"));
    }
    tx.exec_batch(
        "INSERT INTO rc_log (room,seq,payload) VALUES (?,?,?)",
        records.map(|(seq, tag, data)| {
            let mut payload = Vec::with_capacity(1 + data.len());
            payload.push(tag);
            payload.extend_from_slice(data);
            (name, seq, payload)
        }),
    )
    .map_err(failed)?;
    tx.commit().map_err(failed)
}
