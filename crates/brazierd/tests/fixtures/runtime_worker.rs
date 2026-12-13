use std::{
    env, io,
    io::{Read, Write},
    net::{TcpListener, TcpStream},
    process::Command,
};

fn witness(role: u8) -> io::Result<()> {
    let mut socket = TcpStream::connect(env::var("BRAZIER_TEST_RUNTIME_WITNESS").unwrap())?;
    socket.write_all(&[role])?;
    io::copy(&mut socket, &mut io::sink())?;
    Ok(())
}

fn main() -> io::Result<()> {
    let args: Vec<_> = env::args().collect();
    if args[1] == "--worker" {
        return witness(b'W');
    }
    if args[1] == "-M" {
        let mut worker = Command::new(env::current_exe()?).arg("--worker").spawn()?;
        let result = witness(b'S');
        let _ = worker.kill();
        let _ = worker.wait();
        return result;
    }

    let listener = TcpListener::bind((
        "127.0.0.1",
        args.windows(2).find(|arg| arg[0] == "--port").unwrap()[1]
            .parse::<u16>()
            .unwrap(),
    ))?;
    let mut worker = Command::new(env::current_exe()?).arg("--worker").spawn()?;
    std::thread::spawn(move || {
        for mut connection in listener.incoming().flatten() {
            let mut request = [0; 4096];
            let _ = connection.read(&mut request);
            let _ = connection
                .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\n{}");
        }
    });
    let result = witness(b'S');
    let _ = worker.kill();
    let _ = worker.wait();
    result
}
