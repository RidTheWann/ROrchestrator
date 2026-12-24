export default function Link({ href, children, prefetch, replace, scroll, shallow, passHref, legacyBehavior, ...rest }) {
  return (
    <a href={href} {...rest}>
      {children}
    </a>
  );
}
