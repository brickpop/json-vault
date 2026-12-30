"""A local HTTPS endpoint with a one-use certificate and no external network."""
import os
import socket
import ssl
import subprocess
import sys

subprocess.run([
    "openssl", "req", "-x509", "-newkey", "rsa:2048", "-nodes", "-days", "1",
    "-subj", "/CN=localhost", "-addext", "subjectAltName=IP:127.0.0.1",
    "-addext", "basicConstraints=critical,CA:FALSE", "-keyout", "key", "-out", "cert",
], check=True, stderr=subprocess.PIPE)
context = ssl.SSLContext(ssl.PROTOCOL_TLS_SERVER)
context.load_cert_chain("cert", "key")

with socket.socket() as listener:
    listener.bind(("127.0.0.1", 0))
    listener.listen()
    listener.settimeout(10)
    for trust in (False, True):
        env = dict(os.environ, LSONDB_TLS_TEST_PORT=str(listener.getsockname()[1]))
        env.pop("LSONDB_TLS_TRUST", None)
        if trust:
            env.update(SSL_CERT_FILE=os.path.abspath("cert"), LSONDB_TLS_TRUST="1")
        with subprocess.Popen([sys.argv[1], "--exact", "remote::tls_trust"], env=env) as child:
            try:
                connection, _ = listener.accept()
                connection.settimeout(5)
                try:
                    with context.wrap_socket(connection, server_side=True) as tls:
                        assert trust
                        request = tls.makefile("rb")
                        lines = []
                        for line in request:
                            if line == b"\r\n":
                                break
                            lines.append(line)
                        assert b"Authorization: Basic eC1hY2Nlc3MtdG9rZW46Zml4dHVyZQ==\r\n" in lines
                        tls.sendall(b"HTTP/1.1 403 Forbidden\r\nContent-Length: 0\r\n\r\n")
                except ssl.SSLError:
                    assert not trust
                assert child.wait(timeout=10) == 0
            finally:
                if child.poll() is None:
                    child.kill()
