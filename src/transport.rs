use std::{
    io::{self, Read, Write},
    time::Duration,
};

const READ_TIMEOUT: Duration = Duration::from_millis(5);
const WRITE_TIMEOUT: Duration = Duration::from_millis(500);

pub trait TimedPort: Read + Write {
    fn set_io_timeout(&mut self, timeout: Duration) -> io::Result<()>;
}

impl TimedPort for Box<dyn serialport::SerialPort> {
    fn set_io_timeout(&mut self, timeout: Duration) -> io::Result<()> {
        self.set_timeout(timeout).map_err(Into::into)
    }
}

pub struct SerialTransport<Port> {
    port: Port,
}

impl SerialTransport<Box<dyn serialport::SerialPort>> {
    pub fn open(name: &str) -> io::Result<Self> {
        let port = serialport::new(name, 115_200)
            .timeout(READ_TIMEOUT)
            .open()?;
        Self::new(port)
    }
}

impl<Port: TimedPort> SerialTransport<Port> {
    fn new(port: Port) -> io::Result<Self> {
        let mut transport = Self { port };
        transport.write_all(b"\n")?;
        Ok(transport)
    }
}

impl<Port: TimedPort> Read for SerialTransport<Port> {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        self.port.read(buffer)
    }
}

impl<Port: TimedPort> Write for SerialTransport<Port> {
    fn write(&mut self, buffer: &[u8]) -> io::Result<usize> {
        self.port.set_io_timeout(WRITE_TIMEOUT)?;
        let result = self.port.write(buffer);
        let restored = self.port.set_io_timeout(READ_TIMEOUT);
        match result {
            Ok(count) => restored.map(|()| count),
            Err(error) => Err(error),
        }
    }

    fn flush(&mut self) -> io::Result<()> {
        Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "Serial flush is not bounded by Windows write timeouts",
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[derive(Default)]
    struct FakePort {
        timeouts: Vec<Duration>,
        bytes: Vec<u8>,
        fail_write: bool,
        fail_timeout: Option<Duration>,
    }

    impl Read for FakePort {
        fn read(&mut self, _: &mut [u8]) -> io::Result<usize> {
            assert_eq!(self.timeouts.last(), Some(&READ_TIMEOUT));
            Err(io::ErrorKind::TimedOut.into())
        }
    }

    impl Write for FakePort {
        fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
            assert_eq!(self.timeouts.last(), Some(&WRITE_TIMEOUT));
            if self.fail_write {
                return Err(io::ErrorKind::TimedOut.into());
            }
            let count = bytes.len().min(7);
            self.bytes.extend_from_slice(&bytes[..count]);
            Ok(count)
        }

        fn flush(&mut self) -> io::Result<()> {
            panic!("Native serial flush must not be called")
        }
    }

    impl TimedPort for FakePort {
        fn set_io_timeout(&mut self, timeout: Duration) -> io::Result<()> {
            self.timeouts.push(timeout);
            if self.fail_timeout == Some(timeout) {
                Err(io::ErrorKind::BrokenPipe.into())
            } else {
                Ok(())
            }
        }
    }

    #[test]
    fn writes_use_a_safe_timeout_and_reconnect_starts_a_fresh_line() {
        let mut transport = SerialTransport::new(FakePort::default()).unwrap();
        let command = crate::protocol::encode_command(&crate::protocol::build_ping());
        transport.write_all(&command).unwrap();
        assert_eq!(transport.port.bytes, [b"\n".as_slice(), &command].concat());
        assert_eq!(
            transport.read(&mut [0]).unwrap_err().kind(),
            io::ErrorKind::TimedOut
        );
        assert_eq!(
            transport.flush().unwrap_err().kind(),
            io::ErrorKind::Unsupported
        );
    }

    #[test]
    fn failed_writes_restore_read_timeout_and_configuration_errors_are_not_hidden() {
        let mut transport = SerialTransport::new(FakePort::default()).unwrap();
        transport.port.fail_write = true;
        assert_eq!(
            transport.write(b"test").unwrap_err().kind(),
            io::ErrorKind::TimedOut
        );
        assert_eq!(transport.port.timeouts.last(), Some(&READ_TIMEOUT));
        transport.port.fail_write = false;
        transport.port.fail_timeout = Some(READ_TIMEOUT);
        assert_eq!(
            transport.write(b"test").unwrap_err().kind(),
            io::ErrorKind::BrokenPipe
        );
        transport.port.fail_timeout = Some(WRITE_TIMEOUT);
        let bytes_before = transport.port.bytes.len();
        assert!(transport.write(b"test").is_err());
        assert_eq!(transport.port.bytes.len(), bytes_before);
    }
}
