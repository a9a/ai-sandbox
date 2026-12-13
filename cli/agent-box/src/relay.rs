use crate::config::HostForward;
use std::io;
use std::net::{TcpListener, TcpStream};
use std::thread;

/// Starts loopback-only relays for the lifetime of the launcher process.
/// Docker Desktop reaches these through host.docker.internal; they are never
/// exposed on a LAN interface.
pub(crate) fn serve(forwards: &[HostForward]) -> Result<(), String> {
    for forward in forwards {
        let listener = TcpListener::bind(("127.0.0.1", forward.host_port())).map_err(|error| {
            format!(
                "cannot bind host relay '{}' on 127.0.0.1:{}: {error}",
                forward.name,
                forward.host_port()
            )
        })?;
        let target = forward.target;
        thread::spawn(move || {
            for stream in listener.incoming().flatten() {
                thread::spawn(move || relay(stream, target));
            }
        });
    }
    loop {
        thread::park();
    }
}

fn relay(client: TcpStream, target: std::net::SocketAddr) {
    let Ok(server) = TcpStream::connect(target) else {
        return;
    };
    let Ok(client_read) = client.try_clone() else {
        return;
    };
    let Ok(server_read) = server.try_clone() else {
        return;
    };
    let copy_up = thread::spawn(move || io::copy(&mut &client_read, &mut &server));
    let _ = io::copy(&mut &server_read, &mut &client);
    let _ = copy_up.join();
}
