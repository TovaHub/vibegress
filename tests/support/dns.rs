//! A private loopback resolver with ordered answers and controllable failures.
use hickory_resolver::proto::{
    op::{Message, MessageType, ResponseCode},
    rr::{RData, Record, RecordType, rdata::A},
};
use std::{
    io::ErrorKind,
    net::{Ipv4Addr, UdpSocket},
    sync::{Arc, Mutex},
    thread::{self, JoinHandle},
    time::Duration,
};

struct State {
    answer: Option<(Vec<Ipv4Addr>, u32)>,
    failures: usize,
    stopping: bool,
}

pub struct Dns {
    pub port: u16,
    state: Arc<Mutex<State>>,
    worker: Option<JoinHandle<()>>,
}

impl Dns {
    pub fn new() -> Self {
        let socket = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        socket
            .set_read_timeout(Some(Duration::from_millis(50)))
            .unwrap();
        let port = socket.local_addr().unwrap().port();
        let state = Arc::new(Mutex::new(State {
            answer: Some((vec![Ipv4Addr::LOCALHOST], 1)),
            failures: 0,
            stopping: false,
        }));
        let shared = state.clone();
        let worker = thread::spawn(move || {
            let mut packet = [0; 4096];
            while !shared.lock().unwrap().stopping {
                let (len, peer) = match socket.recv_from(&mut packet) {
                    Ok(received) => received,
                    Err(e) if matches!(e.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut) => {
                        continue;
                    }
                    Err(e) => panic!("DNS receive failed: {e}"),
                };
                let mut response = Message::from_vec(&packet[..len]).unwrap();
                response.metadata.message_type = MessageType::Response;
                response.metadata.authoritative = true;
                response.metadata.recursion_available = true;
                let answer = shared.lock().unwrap().answer.clone();
                if let Some((ips, ttl)) = answer {
                    let query = &response.queries[0];
                    if query.query_type() == RecordType::A {
                        let name = query.name().clone();
                        for ip in ips {
                            response.add_answer(Record::from_rdata(
                                name.clone(),
                                ttl,
                                RData::A(A(ip)),
                            ));
                        }
                    }
                } else {
                    response.metadata.response_code = ResponseCode::ServFail;
                    shared.lock().unwrap().failures += 1;
                }
                socket.send_to(&response.to_vec().unwrap(), peer).unwrap();
            }
        });
        Self {
            port,
            state,
            worker: Some(worker),
        }
    }

    pub fn set(&self, ip: Option<&str>) {
        self.state.lock().unwrap().answer = ip.map(|value| (vec![value.parse().unwrap()], 1));
    }

    #[cfg(target_os = "linux")]
    pub fn records(&self, ips: &[&str], ttl: u32) {
        let values = ips.iter().map(|ip| ip.parse().unwrap()).collect();
        self.state.lock().unwrap().answer = Some((values, ttl));
    }

    pub fn failed(&self) -> usize {
        self.state.lock().unwrap().failures
    }
}

impl Drop for Dns {
    fn drop(&mut self) {
        self.state.lock().unwrap().stopping = true;
        if let Err(error) = self.worker.take().unwrap().join()
            && !thread::panicking()
        {
            std::panic::resume_unwind(error);
        }
    }
}
