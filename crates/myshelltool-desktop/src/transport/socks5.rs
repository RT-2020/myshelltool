//! Control messages for a local-only SOCKS5 TCP CONNECT listener.

use crate::auth::endpoint;
use std::{
    io,
    net::{Ipv4Addr, Ipv6Addr},
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpStream,
};

pub(super) async fn destination(client: &mut TcpStream) -> io::Result<(String, u16)> {
    let mut greeting = [0; 2];
    client.read_exact(&mut greeting).await?;
    if greeting[0] != 5 {
        return Err(invalid());
    }
    let mut methods = vec![0; usize::from(greeting[1])];
    client.read_exact(&mut methods).await?;
    if !methods.contains(&0) {
        client.write_all(&[5, 0xff]).await?;
        return Err(invalid());
    }
    client.write_all(&[5, 0]).await?;
    let mut request = [0; 4];
    client.read_exact(&mut request).await?;
    if request[0] != 5 || request[2] != 0 {
        return Err(invalid());
    }
    if request[1] != 1 {
        reply(client, 7).await?;
        return Err(invalid());
    }
    let host = match request[3] {
        1 => {
            let mut octets = [0; 4];
            client.read_exact(&mut octets).await?;
            Ipv4Addr::from(octets).to_string()
        }
        3 => {
            let length = client.read_u8().await?;
            let mut domain = vec![0; usize::from(length)];
            client.read_exact(&mut domain).await?;
            if !domain
                .iter()
                .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'-' | b'_'))
            {
                reply(client, 8).await?;
                return Err(invalid());
            }
            String::from_utf8(domain).map_err(|_| invalid())?
        }
        4 => {
            let mut octets = [0; 16];
            client.read_exact(&mut octets).await?;
            Ipv6Addr::from(octets).to_string()
        }
        _ => {
            reply(client, 8).await?;
            return Err(invalid());
        }
    };
    let port = client.read_u16().await?;
    if endpoint(&host, port).is_err() {
        reply(client, 8).await?;
        return Err(invalid());
    }
    Ok((host, port))
}

pub(super) async fn reply(client: &mut TcpStream, result: u8) -> io::Result<()> {
    // The SSH peer does not report its outbound socket address.
    client.write_all(&[5, result, 0, 1, 0, 0, 0, 0, 0, 0]).await
}

fn invalid() -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, "invalid SOCKS5 request")
}
