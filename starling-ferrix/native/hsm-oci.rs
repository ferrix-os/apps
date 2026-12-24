pub const KMS:&str="envsiizraagpe-crypto.kms.eu-frankfurt-1.oraclecloud.com";
#[derive(Clone,Copy,Debug,Eq,PartialEq)]
pub enum Slot { Web, Voice }
impl Slot {
    fn id(self)->&'static str {
        match self {
            Self::Web=>"ocid1.key.oc1.eu-frankfurt-1.envsiizraagpe.abtheljt6mti4cxwweulb6gnmd6tiw5n4e3lnmorye5iuei6bdwha3sa77wq",
            Self::Voice=>"ocid1.key.oc1.eu-frankfurt-1.envsiizraagpe.abtheljsiyvgmkld32g5mtwrsm4lozbty6tplzt5hmdcpdbxrgxw5g2bfu6a",
        }
    }
}
impl Session {
    pub fn fresh(&self,now:u64)->bool {
        now.checked_sub(self.issued).is_some_and(|age|age<2400)
    }
    // Called only by the TLS context encoder or the offline enrollment tool.
    /// `ask` carries one request to the KMS and brings back its reply's body.
    pub fn sign_digest(&mut self,now:u64,slot:Slot,digest:&[u8;48],ask:impl FnOnce(&[u8])->Res<Z<Vec<u8>>>)->Res<Vec<u8>> {
        let path="/20180608/sign";
        let d=date(now)?;
        let body=format!(r#"{{"keyId":"{}","message":"{}","messageType":"DIGEST","signingAlgorithm":"ECDSA_SHA_384"}}"#,slot.id(),B64.encode(digest));
        let hash=B64.encode(Sha256::digest(body.as_bytes()));
        let n=body.len();
        let canonical=format!("date: {d}\n(request-target): post {path}\nhost: {KMS}\ncontent-length: {n}\ncontent-type: application/json\nx-content-sha256: {hash}");
        let kid=Z::new(format!("ST{dollar}{}",self.token.as_str(),dollar='$'));
        let auth=signature(&self.session,&mut self.rng,&kid,"date (request-target) host content-length content-type x-content-sha256",&canonical)?;
        let req=Z::new(format!("POST {path} HTTP/1.1\r\nHost: {KMS}\r\nDate: {d}\r\nContent-Length: {n}\r\nContent-Type: application/json\r\nx-content-sha256: {hash}\r\nAuthorization: {}\r\n\r\n{body}",auth.as_str()));
        let reply=ask(req.as_bytes())?;
        if value(&reply,"/keyId")?.as_str()!=slot.id(){return Err(56)}
        let sig=B64.decode(value(&reply,"/signature")?.as_bytes()).map_err(|_|57u16)?;
        if !(8..=104).contains(&sig.len())||sig[0]!=0x30||usize::from(sig[1])+2!=sig.len(){return Err(58)}
        Ok(sig)
    }
    pub fn sign_server(&mut self,now:u64,slot:Slot,hash:&[u8],ask:impl FnOnce(&[u8])->Res<Z<Vec<u8>>>)->Res<Vec<u8>> {
        if !matches!(hash.len(),32|48){return Err(59)}
        let mut h=sha2::Sha384::new();
        h.update([0x20;64]);
        h.update(b"TLS 1.3, server CertificateVerify\0");
        h.update(hash);
        self.sign_digest(now,slot,&h.finalize().into(),ask)
    }
}
