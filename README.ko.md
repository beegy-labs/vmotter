# VMOtter

**한국어** · [English](README.md) · [프로젝트 홈페이지](https://vmotter.com/) · [패치 노트](https://vmotter.com/patch-notes)

**가지고 있는 KVM 서버로 작은 프라이빗 클라우드를 직접 만든다.**

> **현재 개발 중**
> 홈랩 규모에서 가상 머신과 서버를 간단하게 관리하기 위해 만드는 프로젝트입니다.

VMOtter는 KVM에서 Ubuntu VM을 만들고, 웹에서 인스턴스와 인프라를 관리하는 도구다.
서버 한 대에서 시작하고 자원이 필요해지면 워커를 추가한다.

## 작게 시작하기

| 하고 싶은 일 | 필요한 구성 |
| --- | --- |
| KVM 한 대의 자원을 확인하고 VM 만들기 | `vmotter` CLI와 libvirt |
| 웹에서 VM 만들기 | Rust 컨트롤러, 로컬 PostgreSQL, Svelte 대시보드 추가 |
| 서버 여러 대 관리하기 | 각 워커에 같은 바이너리를 설치하고 컨트롤러에 SSH 접속 정보 등록 |

[Ubuntu 설치부터 첫 VM 생성까지](docs/install.ko.md) · [최소 설정 예시](examples/controller.minimal.json)

Ubuntu 워커 설치 스크립트는 물리 서버 지표 수집을 위해 Node Exporter를 함께 설치하며 기존 exporter가 있으면 재사용한다.

컨트롤러 설정과 DB를 준비한 뒤 `vmotter doctor --config <설정 파일>`로 워커 연결과 저장 공간을 확인할 수 있다.

이미 KVM 호스트가 준비되어 있다면 저장소 루트에서 아래 명령으로 가용 자원과 VM 목록을 확인할 수 있다.

```sh
cargo build --locked
target/debug/vmotter capacity
target/debug/vmotter instances
```

## 동작 방식

```text
브라우저 → VMOtter 컨트롤러 → 로컬 Unix 소켓으로 PostgreSQL 연결
                   └── SSH → 각 KVM 호스트의 vmotter → libvirt → Ubuntu VM
```

컨트롤러는 요청한 이미지가 있고 CPU와 메모리가 충분한 워커를 고른다.
디스크는 해당 호스트에 남는다. 워커에서는 요청이 있을 때 SSH로 CLI를 실행한다.
처음에는 한 서버에서 컨트롤러와 워커를 함께 실행해도 된다.

**Console**에서는 VM 생성, 사용량 확인, 게스트 접속을 한다.
**Admin**에서는 인프라 현황, 호스트 등록 정보, 이벤트, 작업, 템플릿과 네트워크를 관리한다.
기본 설정에서는 두 영역을 한 대시보드에서 사용한다.

**관리**에서 설정을 변경하고 **모니터**에서 자원과 트래픽을 확인한다.
[Admin과 Console 미리보기](https://vmotter.com/)에서는 두 화면을 전환하며 예시 환경을 둘러볼 수 있다.

## SSH로 VM에 접속하기

공인 IPv4의 TCP 22를 VM의 TCP 22로 전달하는 Edge 규칙이 적용되고,
VM의 공개 DNS 레코드가 게시되면 일반 OpenSSH로 접속한다.

```sh
ssh ubuntu@a1b2c3d4e5f6g7h8.seoul.public.example.com
```

VM에 할당된 공개 호스트 이름과 `ubuntu` 계정에 등록한 키를 사용한다.
OpenSSH는 VMOtter CLI나 Console 로그인 없이 Edge를 경유해 접속한다.
여러 VM이 공인 IPv4를 공유한다면 해당 VM에 배정한 외부 포트를 지정한다.

```sh
ssh -p 2201 ubuntu@ssh.example.com
```

Console에서 브라우저 SSH도 쓸 수 있다. [SSH와 Edge 설정](docs/install.ko.md#ssh와-edge-설정)을 참고한다.

## 필요한 기능만 추가하기

- [사설 DHCP, DNS와 로드 밸런서](docs/guest-network.md) · [VM과 Pod의 인터넷 공유](docs/shared-internet.ko.md)
- [단일 호스트 격리 서브넷](examples/internal-network/README.md)
- [기존 Kubernetes 클러스터의 프로젝트 접근 설정](examples/kubernetes-project/README.md)
- [ClickHouse로 VM과 로드 밸런서 이력 저장](examples/clickhouse/README.md)
- [OpenTelemetry 게이트웨이와 로그 보관](examples/monitoring/README.md)

기본 VM 구성은 Ansible, Kubernetes, OpenTelemetry, ClickHouse 없이 동작한다.
워커를 관리할 클러스터는 `worker_cluster`에 설정한다. 추가 클러스터는
`admin_clusters`에 등록해 전체 현황에서 보고서를 조회할 수 있다.
격리 서브넷 예제는 워커 CLI를 사용하며 웹에서 관리형 서브넷으로 배치하는 기능은 개발 중이다.

## 직접 고쳐 쓰기

VM 생성 요청을 따라가려면 [대시보드](apps/dashboard/src/App.svelte),
[컨트롤러](crates/vmotter-control/src/web.rs), [libvirt 실행 코드](crates/vmotter-worker/src/provision.rs)
순서로 읽으면 된다. 호스트 작업은 [CLI](crates/vmotter-cli/src/main.rs)에서도 실행할 수 있다.

[Apache-2.0](LICENSE)
