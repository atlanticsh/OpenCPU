"""A TCP and UDP echo server on 127.0.0.1, for recording nettest under qemu.

Prints the port it serves and a port nothing listens on, then serves until
killed. TCP connections are echoed until end of file, then closed.
"""
import socket
import sys
import threading


def tcp_client(conn):
    with conn:
        while data := conn.recv(65536):
            conn.sendall(data)


def tcp(listener):
    while True:
        conn, _ = listener.accept()
        threading.Thread(target=tcp_client, args=(conn,), daemon=True).start()


def udp(sock):
    while True:
        data, addr = sock.recvfrom(65536)
        sock.sendto(data, addr)


def main():
    listener = socket.socket()
    listener.bind(("127.0.0.1", 0))
    listener.listen()
    port = listener.getsockname()[1]
    dgram = socket.socket(socket.AF_INET, socket.SOCK_DGRAM)
    dgram.bind(("127.0.0.1", port))
    spare = socket.socket()
    spare.bind(("127.0.0.1", 0))
    closed = spare.getsockname()[1]
    spare.close()
    print(port, closed, flush=True)
    threading.Thread(target=udp, args=(dgram,), daemon=True).start()
    tcp(listener)


if __name__ == "__main__":
    sys.exit(main())
