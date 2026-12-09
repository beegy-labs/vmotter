# VMOtter

**한국어** · [English](README.md)

VMOtter는 KVM 호스트 몇 대에서 Ubuntu VM을 돌리기 위한 오픈소스다.
웹 관리 화면에서 VM을 만들면 기존 Ubuntu 워커가 libvirt로 VM을 실행한다.
중앙 관리 노드는 작업 이력을 PostgreSQL에 기록한다.

## 실행

워커에 `virtinst`, `qemu-utils`, `libvirt-clients`를 설치한다.
libvirt와 VM 저장 디렉터리에 접근할 수 있는 계정을 쓴다.
관리 노드에서 CLI와 웹 화면을 빌드한다.

```sh
cargo build --locked
npm --prefix apps/dashboard ci
npm --prefix apps/dashboard run build
```

각 워커에 `vmotter` 바이너리를 설치하고 SSH 호스트 키를 확인한다.
[설정 예시](examples/controller.json)를 저장소 밖에 복사해 워커 주소,
저장 경로, 검증한 Ubuntu 이미지를 지정한다. VM이 원본 qcow2 이미지를
참조하므로 이미지 파일은 같은 경로에 둔다.

`VMOTTER_DATABASE_URL`에는 PostgreSQL Unix 소켓 연결 문자열을,
`VMOTTER_ADMIN_TOKEN`에는 32자 이상의 무작위 토큰을 설정한다.
`admin` 계정으로 로그인한다. 기본 비밀번호는 이 토큰이다. HTTPS 프록시로
공개하기 전 `VMOTTER_ADMIN_PASSWORD_HASH`에 별도의 Argon2id 비밀번호 해시를 설정한다.

```sh
target/debug/vmotter serve --config /path/to/controller.json
```

관리 노드에서 `http://127.0.0.1:8088`을 열거나 SSH 터널로 접속한다.
관리 화면에서 이미지와 크기를 선택하면 VMOtter가 워커를 배정한다.

HTTPS 대시보드를 분리할 때는 컨트롤러의 `dashboard_hosts.console`과
`dashboard_hosts.admin`에 각 호스트 이름을 설정한다. 인스턴스 콘솔은
VM과 로드 밸런서를 관리하고, 인프라 콘솔은 노드·도메인·관리자 계정을
관리한다.

새 VM의 **브라우저에서 SSH 연결**을 누르면 콘솔에서 터미널을 열 수 있다.
로컬에 VMOtter CLI와 OpenSSH를 설치했다면 터미널에서도 접속할 수 있다.

```sh
vmotter ssh --console https://console.example.com VM_NAME_OR_UUID
```

프롬프트에는 콘솔의 `admin` 비밀번호를 입력한다. VMOtter가 임시 SSH
인증서를 발급하고 HTTPS를 통해 VM의 사설 DHCP 주소에 연결한다.
컨트롤러의 `ssh_user_ca`에 VM 접속용 Ed25519 CA 경로를 설정하고, 사설
DHCP와 콘솔 프록시의 WebSocket 업그레이드를 활성화한다. 기존 VM은
게스트에 SSH 설정이 들어 있어야 접속할 수 있다.

관리자 비밀번호는 **설정 → 계정**에서 바꿀 수 있다. 변경하면 브라우저
세션이 만료된다. 비밀번호 해시와 세션은 PostgreSQL에 저장되므로 컨트롤러를
재시작해도 로그인 상태가 유지된다. 콘솔은 처음에
브라우저 언어를 사용하고, 언어 선택기에서 바꾼 값은 이후 방문에도 유지한다.

워커 등록 설정의 `cpu_allocation_percent`로 초기 vCPU 할당 배수를 정한다.
기본값은 100%다. 논리 CPU가 3개 이상이면 호스트용 1개를 먼저 확보하고
나머지에 배수를 적용한다. 정지한 VM에 할당된 vCPU도 합계에 포함된다.
**Nodes** 화면에서 저장한 값은 PostgreSQL에 남고 등록 설정의 값보다
우선한다.

[게스트 네트워크와 DNS](docs/guest-network.md) ·
[릴리스 범위](docs/scope.md)

## 라이선스

[Apache-2.0](LICENSE)
