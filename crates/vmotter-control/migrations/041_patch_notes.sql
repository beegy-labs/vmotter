CREATE TABLE IF NOT EXISTS vmotter.patch_notes (
    id uuid PRIMARY KEY,
    release_date date NOT NULL,
    title text NOT NULL CHECK (char_length(title) BETWEEN 1 AND 120),
    added text NOT NULL DEFAULT '' CHECK (char_length(added) <= 6000),
    changed text NOT NULL DEFAULT '' CHECK (char_length(changed) <= 6000),
    fixed text NOT NULL DEFAULT '' CHECK (char_length(fixed) <= 6000),
    is_published boolean NOT NULL DEFAULT false,
    revision integer NOT NULL DEFAULT 1 CHECK (revision > 0),
    CHECK (added <> '' OR changed <> '' OR fixed <> '')
);

CREATE INDEX IF NOT EXISTS patch_notes_published_date
    ON vmotter.patch_notes (release_date DESC, id DESC) WHERE is_published;

-- Import the initial development history once. An unpublished entry keeps its ID.
INSERT INTO vmotter.patch_notes (id, release_date, title, added, changed, fixed, is_published) VALUES
    ('463a8515-a974-51f8-b7fc-672197add0ee', '2026-12-16', 'VMOtter development update', '- Admin inventory for physical servers, regions, zones, VPCs, and VKS capacity. VKS views include control plane observations, worker group allocations, and pod counts.
- Worker bridge policy and virtual NIC inspection, plus Edge ingress and egress traffic counters.
- Worker installation and internal network examples.', '- Admin and Console now group their pages under Manage and Monitor. The Svelte dashboard shares navigation, API handling, and chart components.
- The Rust controller groups storage, VM placement, networking, access, and VKS code by responsibility. PostgreSQL setup consolidates 40 SQL files into two while preserving the existing execution order and DNS backfill.
- The homepage explains the project''s homelab focus and development status. Dashboard and site branding use the transparent VMOtter mark.', '- The logo now adapts to the login, loading, sidebar, and homepage backgrounds. The favicon and Apple touch icon use the same transparent mark.', true),
    ('db279b69-e234-5007-817c-270c5ef699d9', '2026-12-13', 'VMOtter development update', '- VKS worker groups, worker release management, and monitoring for the personal Kubernetes setup.
- Shared internet for VMs and project pods. The gateway provides DHCP, DNS, and NAT, with VXLAN connecting guest networks across KVM hosts. Console includes a VM connectivity check and project pod internet settings.', '', '', true),
    ('35d9b4f5-9779-5cb1-b702-aada0ab5de97', '2026-12-10', 'VMOtter development update', '- Browser SSH and device SSH key management, including PEM import.
- Regional public DNS configuration for VM hostnames, with Cloudflare integration.', '', '- Sign-in sessions persist across controller updates.
- Region validation and DNS settings feedback are clearer.', true),
    ('34d1e626-cb1b-5937-a17d-10acd79e6ceb', '2026-12-09', 'VMOtter development update', '- The Rust controller, KVM worker CLI, and Svelte dashboard for Ubuntu VMs.
- Automatic VM placement, per-host vCPU allocation, instance deletion, and Edge routing.
- Private and public VM names, HTTPS load balancing, and separate Admin and Console surfaces.
- Administrator password changes and Korean, English, Japanese, and Simplified Chinese dashboard languages.', '', '', true)
ON CONFLICT (id) DO NOTHING;
