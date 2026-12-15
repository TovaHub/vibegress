use crate::{
    config::{CookieField, ErrorPage, Https, MethodPolicy, RequestField, UpstreamMethod},
    tls::{Certificate, Challenge},
    upstream::Group,
};
use arc_swap::ArcSwap;
use std::{collections::BTreeMap, sync::Arc};

#[derive(Clone)]
pub struct Route {
    pub label: Arc<str>,
    pub strip_prefix: bool,
    pub chunked_response: bool,
    pub cookie_fields: Arc<[CookieField]>,
    pub request_fields: Arc<[RequestField]>,
    pub group: Arc<Group>,
    pub error_page: Option<Arc<ErrorPage>>,
    pub upstream_method: Option<Arc<UpstreamMethod>>,
    pub upgrade_protocol: Option<hyper::header::HeaderValue>,
}

#[derive(Clone)]
pub struct Site {
    pub identity: String,
    pub mode: Https,
    pub method_policy: MethodPolicy,
    pub routes: BTreeMap<String, Route>,
    pub certificate: Option<Arc<Certificate>>,
    pub challenge: Option<Challenge>,
}
#[derive(Clone, Default)]
pub struct View {
    pub revision: String,
    pub generation: u64,
    pub sites: BTreeMap<String, Site>,
}
#[derive(Clone, Default)]
pub struct Reader(Arc<ArcSwap<View>>);
pub struct Publisher(pub Reader);
impl Reader {
    pub fn read(&self) -> Arc<View> {
        self.0.load_full()
    }
}
impl Publisher {
    pub fn publish(&self, view: Arc<View>) {
        self.0.0.store(view)
    }
}
