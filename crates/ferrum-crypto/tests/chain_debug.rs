use ferrum_crypto::x509::{Certificate, load_system_roots, verify_chain};

#[test]
fn example_com_chain() {
    let pems = [include_str!("data/ex0.pem"), include_str!("data/ex1.pem"), include_str!("data/ex2.pem"), include_str!("data/ex3.pem")];
    let mut chain = Vec::new();
    for (i, pem) in pems.iter().enumerate() {
        let der = ferrum_crypto::encoding::pem_decode(pem, "CERTIFICATE").unwrap();
        let cert = Certificate::parse(&der).unwrap();
        eprintln!("cert{i} sigalg={:?} ca={}", cert.sig_alg, cert.ca);
        chain.push(der);
    }
    let c0=chain_cert(0); let c1=chain_cert(1); let c2=chain_cert(2); let c3=chain_cert(3);
    eprintln!("leaf by cert1={}", c0.verify_signed_by(&c1));
    fn chain_cert(i: usize) -> Certificate {
        let pems = [include_str!("data/ex0.pem"), include_str!("data/ex1.pem"), include_str!("data/ex2.pem"), include_str!("data/ex3.pem")];
        let der = ferrum_crypto::encoding::pem_decode(pems[i], "CERTIFICATE").unwrap();
        Certificate::parse(&der).unwrap()
    }
    eprintln!("cert1 by cert2={}", c1.verify_signed_by(&c2));
    eprintln!("cert2 by cert3={}", c2.verify_signed_by(&c3));
    let roots = load_system_roots();
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_secs() as i64;
    let need = c3.issuer.clone();
    eprintln!("root match={}", roots.iter().filter_map(|r| Certificate::parse(r).ok()).any(|c| c.subject == need));
    eprintln!("root selfsig={}", roots.iter().filter_map(|r| Certificate::parse(r).ok()).any(|c| c.subject == need && c.verify_signed_by(&c)));
    let result = verify_chain(&chain, &roots, "example.com", now);
    eprintln!("result={:?}", result);
    assert!(result.is_ok());
}
