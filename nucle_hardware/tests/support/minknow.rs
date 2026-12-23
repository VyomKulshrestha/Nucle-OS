//! A stand-in for MinKNOW on loopback: a manager with one running position,
//! and that position's protocol service, both over TLS with a certificate made
//! for the test. Used by this crate's tests and by the CLI's.

use nucle_hardware::nanopore::pb::minknow_api::{manager, protocol};
use std::convert::Infallible;
use std::net::TcpListener as StdTcpListener;
use std::pin::Pin;
use std::sync::{Arc, Mutex};
use std::task::{Context, Poll};
use tonic::codegen::{http, tokio_stream, Body, BoxFuture, Service, StdError};
use tonic::server::{NamedService, ServerStreamingService, UnaryService};
use tonic::transport::{Identity, Server, ServerTlsConfig};
use tonic::{Request, Response, Status};

/// How the stand-in answers.
#[derive(Clone)]
pub struct Answers {
    /// The id it gives a run it starts.
    pub run_id: &'static str,
    /// Added to the port it gives for its position.
    pub port_offset: u32,
    /// The manager answers with an HTTP redirect to this address instead.
    pub redirect: Option<String>,
}

impl Default for Answers {
    fn default() -> Self {
        Answers { run_id: "run-123", port_offset: 0, redirect: None }
    }
}

pub struct MinKnow {
    pub manager_port: u16,
    /// The certificate a client has to trust, as PEM.
    pub certificate: String,
    /// The runs asked for, as they came.
    pub started: Arc<Mutex<Vec<protocol::StartProtocolRequest>>>,
    /// The runs whose state was asked for.
    pub polled: Arc<Mutex<Vec<String>>>,
}

impl MinKnow {
    pub fn start(answers: Answers) -> MinKnow {
        let certified = rcgen::generate_simple_self_signed(vec!["localhost".to_string()]).unwrap();
        let (certificate, key) = (certified.cert.pem(), certified.key_pair.serialize_pem());
        let listen = || {
            let listener = StdTcpListener::bind("127.0.0.1:0").unwrap();
            let port = listener.local_addr().unwrap().port();
            (listener, port)
        };
        let (protocol_listener, protocol_port) = listen();
        let (manager_listener, manager_port) = listen();
        let (started, polled) = (Arc::default(), Arc::default());
        let protocols = ProtocolMock { run_id: answers.run_id, started: Arc::clone(&started), polled: Arc::clone(&polled) };
        spawn_server(protocol_listener, protocols, certificate.clone(), key.clone());
        let manager = ManagerMock { position_port: u32::from(protocol_port) + answers.port_offset, redirect: answers.redirect };
        spawn_server(manager_listener, manager, certificate.clone(), key);
        MinKnow { manager_port, certificate, started, polled }
    }
}

#[derive(Clone)]
struct ManagerMock {
    position_port: u32,
    redirect: Option<String>,
}

impl NamedService for ManagerMock {
    const NAME: &'static str = "minknow_api.manager.ManagerService";
}

impl<B> Service<http::Request<B>> for ManagerMock
where
    B: Body + Send + 'static,
    B::Error: Into<StdError> + Send + 'static,
{
    type Response = http::Response<tonic::body::Body>;
    type Error = Infallible;
    type Future = BoxFuture<Self::Response, Self::Error>;

    fn poll_ready(&mut self, _cx: &mut Context<'_>) -> Poll<Result<(), Self::Error>> {
        Poll::Ready(Ok(()))
    }

    fn call(&mut self, request: http::Request<B>) -> Self::Future {
        if let Some(to) = self.redirect.clone() {
            return Box::pin(async move {
                Ok(http::Response::builder().status(307).header(http::header::LOCATION, to).body(tonic::body::Body::default()).unwrap())
            });
        }
        if request.uri().path() == "/minknow_api.manager.ManagerService/flow_cell_positions" {
            let method = FlowCellPositionsMock {
                position_port: self.position_port,
            };
            return Box::pin(async move {
                let mut grpc = tonic::server::Grpc::new(tonic_prost::ProstCodec::default());
                Ok(grpc.server_streaming(method, request).await)
            });
        }
        unimplemented_response()
    }
}

struct FlowCellPositionsMock {
    position_port: u32,
}

impl ServerStreamingService<manager::FlowCellPositionsRequest> for FlowCellPositionsMock {
    type Response = manager::FlowCellPositionsResponse;
    type ResponseStream = OneItemStream<Self::Response>;
    type Future = BoxFuture<Response<Self::ResponseStream>, Status>;

    fn call(&mut self, _request: Request<manager::FlowCellPositionsRequest>) -> Self::Future {
        let response = manager::FlowCellPositionsResponse {
            total_count: 1,
            positions: vec![manager::FlowCellPosition {
                name: "MOCK_POSITION".to_string(),
                state: manager::flow_cell_position::State::Running as i32,
                rpc_ports: Some(manager::flow_cell_position::RpcPorts {
                    secure: self.position_port,
                    ..Default::default()
                }),
                ..Default::default()
            }],
        };
        Box::pin(async move { Ok(Response::new(OneItemStream(Some(Ok(response))))) })
    }
}

#[derive(Clone)]
struct ProtocolMock {
    run_id: &'static str,
    started: Arc<Mutex<Vec<protocol::StartProtocolRequest>>>,
    polled: Arc<Mutex<Vec<String>>>,
}

impl NamedService for ProtocolMock {
    const NAME: &'static str = "minknow_api.protocol.ProtocolService";
}

impl<B> Service<http::Request<B>> for ProtocolMock
where
    B: Body + Send + 'static,
    B::Error: Into<StdError> + Send + 'static,
{
    type Response = http::Response<tonic::body::Body>;
    type Error = Infallible;
    type Future = BoxFuture<Self::Response, Self::Error>;

    fn poll_ready(&mut self, _cx: &mut Context<'_>) -> Poll<Result<(), Self::Error>> {
        Poll::Ready(Ok(()))
    }

    fn call(&mut self, request: http::Request<B>) -> Self::Future {
        let mock = self.clone();
        match request.uri().path() {
            "/minknow_api.protocol.ProtocolService/start_protocol" => Box::pin(async move {
                let mut grpc = tonic::server::Grpc::new(tonic_prost::ProstCodec::default());
                Ok(grpc.unary(StartProtocolMock(mock), request).await)
            }),
            "/minknow_api.protocol.ProtocolService/get_run_info" => Box::pin(async move {
                let mut grpc = tonic::server::Grpc::new(tonic_prost::ProstCodec::default());
                Ok(grpc.unary(GetRunInfoMock(mock), request).await)
            }),
            _ => unimplemented_response(),
        }
    }
}

struct StartProtocolMock(ProtocolMock);

impl UnaryService<protocol::StartProtocolRequest> for StartProtocolMock {
    type Response = protocol::StartProtocolResponse;
    type Future = BoxFuture<Response<Self::Response>, Status>;

    fn call(&mut self, request: Request<protocol::StartProtocolRequest>) -> Self::Future {
        self.0.started.lock().unwrap().push(request.into_inner());
        let run_id = self.0.run_id.to_string();
        Box::pin(async move { Ok(Response::new(protocol::StartProtocolResponse { run_id })) })
    }
}

struct GetRunInfoMock(ProtocolMock);

impl UnaryService<protocol::GetRunInfoRequest> for GetRunInfoMock {
    type Response = protocol::ProtocolRunInfo;
    type Future = BoxFuture<Response<Self::Response>, Status>;

    fn call(&mut self, request: Request<protocol::GetRunInfoRequest>) -> Self::Future {
        self.0.polled.lock().unwrap().push(request.into_inner().run_id);
        Box::pin(async move {
            Ok(Response::new(protocol::ProtocolRunInfo {
                state: protocol::ProtocolState::ProtocolCompleted as i32,
                ..Default::default()
            }))
        })
    }
}

struct OneItemStream<T>(Option<Result<T, Status>>);

impl<T: Unpin> tokio_stream::Stream for OneItemStream<T> {
    type Item = Result<T, Status>;

    fn poll_next(mut self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        Poll::Ready(self.0.take())
    }
}

fn unimplemented_response() -> BoxFuture<http::Response<tonic::body::Body>, Infallible> {
    Box::pin(async move {
        let mut response = http::Response::new(tonic::body::Body::default());
        response.headers_mut().insert(
            tonic::Status::GRPC_STATUS,
            (tonic::Code::Unimplemented as i32).into(),
        );
        response.headers_mut().insert(
            http::header::CONTENT_TYPE,
            tonic::metadata::GRPC_CONTENT_TYPE,
        );
        Ok(response)
    })
}

fn spawn_server<S>(listener: StdTcpListener, service: S, cert_pem: String, key_pem: String)
where
    S: Service<
            http::Request<tonic::body::Body>,
            Response = http::Response<tonic::body::Body>,
            Error = Infallible,
        > + NamedService
        + Clone
        + Send
        + Sync
        + 'static,
    S::Future: Send + 'static,
{
    std::thread::spawn(move || {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        runtime.block_on(async move {
            listener.set_nonblocking(true).unwrap();
            let listener = tokio::net::TcpListener::from_std(listener).unwrap();
            let incoming = tonic::transport::server::TcpIncoming::from(listener);
            Server::builder()
                .tls_config(ServerTlsConfig::new().identity(Identity::from_pem(cert_pem, key_pem)))
                .unwrap()
                .add_service(service)
                .serve_with_incoming(incoming)
                .await
                .unwrap();
        });
    });
}
