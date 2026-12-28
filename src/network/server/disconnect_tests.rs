use super::*;
use std::cell::Cell;

#[test]
fn disconnect_retires_world_once_and_orders_terminal_packets_without_requeueing() {
    let sessions = SessionHub::new([1;16],4);
    let id = sessions.allocate("127.0.0.1:12345".parse().unwrap()).unwrap();
    sessions.set_handshake_state(id, HandshakeState::Connected);
    sessions.set_admin(id,true).unwrap();
    sessions.enter_world(id,"InstanceWorld:disconnect-test:-:-".into()).unwrap();
    // The disconnect writer must not enqueue its final context onto this
    // already full channel or depend on another writer iteration to send it.
    let (sender,receiver) = async_channel::bounded(1);
    sessions.register_writer(id,sender).unwrap();
    sessions.send_packet(id,universe_time_update(42.0)).unwrap();
    let detached = Cell::new(0);
    let packets = prepare_disconnect_packets(&sessions,id,"Server shutting down",&[],None,|world| {
        assert_eq!(world,"InstanceWorld:disconnect-test:-:-");
        assert!(sessions.snapshot(id).unwrap().world.is_none(),"World claimed before actor cleanup");
        assert!(sessions.leave_world(id).is_none(),"reader cleanup cannot detach again");
        detached.set(detached.get()+1);
        Ok(())
    });
    assert_eq!(detached.get(),1);
    assert_eq!(packets.iter().map(|p|p.packet_type).collect::<Vec<_>>(),
        [PacketType::WorldStop,PacketType::ClientContextUpdate,PacketType::ServerDisconnect]);
    let mut stopped = DataReader::new(&packets[0].payload);
    assert_eq!(stopped.read_string().unwrap(),"Removed");
    let mut terminal = DataReader::new(&packets[2].payload);
    assert_eq!(terminal.read_string().unwrap(),"Server shutting down");
    assert!(matches!(receiver.try_recv().unwrap(),SessionCommand::Packet(packet) if packet.packet_type == PacketType::UniverseTimeUpdate));
    assert!(receiver.try_recv().is_err(),"shutdown packets are returned for direct write, never requeued");
    let repeated = prepare_disconnect_packets(&sessions,id,"second",&[],None,|_| {
        detached.set(detached.get()+1);
        Ok(())
    });
    assert_eq!(detached.get(),1);
    assert!(!repeated.iter().any(|p|p.packet_type==PacketType::WorldStop));
}

#[test]
fn disconnect_before_connect_success_never_sends_a_client_context() {
    let sessions = SessionHub::new([2;16],1);
    let id = sessions.allocate("127.0.0.1:12345".parse().unwrap()).unwrap();
    let packets = prepare_disconnect_packets(&sessions,id,"Server shutting down",&[],None,|_|panic!("no World to detach"));
    assert_eq!(packets.iter().map(|p|p.packet_type).collect::<Vec<_>>(),[PacketType::ServerDisconnect]);
}

#[test]
fn failed_world_detach_still_clears_client_before_terminal_disconnect() {
    let sessions = SessionHub::new([3;16],1);
    let id = sessions.allocate("127.0.0.1:12345".parse().unwrap()).unwrap();
    sessions.set_handshake_state(id,HandshakeState::Connected);
    sessions.enter_world(id,"InstanceWorld:disconnect-test:-:-".into()).unwrap();
    let packets = prepare_disconnect_packets(&sessions,id,"stop",&[],None,|_|bail!("simulated actor failure"));
    assert!(sessions.snapshot(id).unwrap().world.is_none());
    assert_eq!(packets.iter().map(|p|p.packet_type).collect::<Vec<_>>(),
        [PacketType::WorldStop,PacketType::ClientContextUpdate,PacketType::ServerDisconnect]);
}
